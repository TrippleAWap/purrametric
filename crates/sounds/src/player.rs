//! Starts and stops sounds.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use dsp::Resampler;

use crate::feed::{Feed, Ticket};
use crate::file::SoundFile;

/// The oldest one makes room for a new one.
pub(crate) const MOST_AT_ONCE: usize = 8;
/// How often to look whether there is room for more. The rings last many times longer.
const PAUSE: Duration = Duration::from_millis(30);
/// Cutting a sound anywhere else than at silence clicks without a fade.
const EDGE_FADE_SECONDS: f64 = 0.005;

/// The part of a file to play, and how loud.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    pub start_seconds: f64,
    /// To the end of the file when `None`.
    pub end_seconds: Option<f64>,
    /// What the sound is multiplied with.
    pub gain: f32,
    /// How much faster than recorded it plays. Faster also sounds higher, like a tape.
    pub speed: f32,
}

impl Default for Clip {
    fn default() -> Self {
        Clip {
            start_seconds: 0.0,
            end_seconds: None,
            gain: 1.0,
            speed: 1.0,
        }
    }
}

/// What happens to a sound, by the name it was started with. The same one can start again before
/// its last end was told, so count them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    Started(String),
    Ended(String),
    /// Comes before the end.
    Failed(String, String),
}

type Tell = Arc<dyn Fn(News) + Send + Sync>;

struct Playing {
    id: String,
    stop: Arc<AtomicBool>,
    /// The bits of an `f32`.
    gain: Arc<AtomicU32>,
    thread: JoinHandle<()>,
}

/// Plays sounds into one or more feeds. Stops them all when it is dropped.
pub struct Player {
    tell: Tell,
    /// Oldest first.
    playing: Vec<Playing>,
}

impl Player {
    /// `tell` is called from several threads.
    pub fn new(tell: impl Fn(News) + Send + Sync + 'static) -> Player {
        Player {
            tell: Arc::new(tell),
            playing: Vec::new(),
        }
    }

    /// What a button does: starts a sound, or stops it if it plays.
    pub fn press(&mut self, id: &str, path: &Path, clip: Clip, feeds: &[Arc<Feed>]) {
        self.playing.retain(|sound| !sound.thread.is_finished());
        if let Some(at) = self.playing.iter().position(|sound| sound.id == id) {
            self.stop(at);
            return;
        }
        if self.playing.len() >= MOST_AT_ONCE {
            self.stop(0);
        }
        self.start(id, path.to_owned(), clip, feeds.to_vec());
    }

    /// Changes how loud a sound is, also while it plays.
    pub fn set_gain(&mut self, id: &str, gain: f32) {
        for sound in self.playing.iter().filter(|sound| sound.id == id) {
            sound.gain.store(gain.to_bits(), Relaxed);
        }
    }

    pub fn stop_all(&mut self) {
        while !self.playing.is_empty() {
            self.stop(0);
        }
    }

    fn stop(&mut self, at: usize) {
        let sound = self.playing.remove(at);
        sound.stop.store(true, Relaxed);
        sound.thread.thread().unpark();
    }

    fn start(&mut self, id: &str, path: PathBuf, clip: Clip, feeds: Vec<Arc<Feed>>) {
        let stop = Arc::new(AtomicBool::new(false));
        let gain = Arc::new(AtomicU32::new(clip.gain.to_bits()));
        let (tell, stopped, name) = (self.tell.clone(), stop.clone(), id.to_owned());
        let louder = gain.clone();
        (self.tell)(News::Started(id.to_owned()));
        let thread = thread::Builder::new()
            .name("sound file".into())
            .spawn(move || {
                // Told however this ends, even if a decoder panics about a broken file.
                let _end = TellEnd {
                    tell: &*tell,
                    id: &name,
                };
                if let Err(reason) = play(&path, clip, &louder, feeds, &stopped) {
                    tell(News::Failed(name.clone(), reason));
                }
            });
        match thread {
            Ok(thread) => self.playing.push(Playing {
                id: id.to_owned(),
                stop,
                gain,
                thread,
            }),
            Err(error) => {
                (self.tell)(News::Failed(id.to_owned(), error.to_string()));
                (self.tell)(News::Ended(id.to_owned()));
            }
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop_all();
    }
}

struct TellEnd<'a> {
    tell: &'a (dyn Fn(News) + Send + Sync),
    id: &'a str,
}

impl Drop for TellEnd<'_> {
    fn drop(&mut self) {
        (self.tell)(News::Ended(self.id.to_owned()));
    }
}

fn play(
    path: &Path,
    clip: Clip,
    gain: &AtomicU32,
    feeds: Vec<Arc<Feed>>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let mut file = SoundFile::open(path)?;
    let rate = file.sample_rate();
    // Read as if it had been recorded at another rate, it plays at another speed.
    let played_rate = (rate as f32 * clip.speed).round().max(1.0) as u32;
    let mut ways: Vec<Way> = (feeds.into_iter())
        .map(|feed| Way::new(feed, played_rate))
        .collect();
    let mut cutter = Cutter::new(clip, rate);
    let mut frames = Vec::new();
    let mut has_sound = false;
    let mut heard_until = Instant::now();
    while file.read(&mut frames) {
        has_sound = true;
        match cutter.cut(&mut frames, f32::from_bits(gain.load(Relaxed))) {
            Cut::Before => continue,
            Cut::After => break,
            Cut::Inside => {}
        }
        for way in &mut ways {
            way.prepare(&frames);
        }
        loop {
            let mut is_waiting = false;
            for way in &mut ways {
                is_waiting |= !way.pass_on();
            }
            if !is_waiting {
                break;
            }
            if is_stopped(stop) {
                return Ok(());
            }
            thread::park_timeout(PAUSE);
        }
        // Without anybody who sets the pace it goes on by the clock, so whoever starts listening
        // later hears it from there.
        heard_until += Duration::from_secs_f64(frames.len() as f64 / f64::from(played_rate));
        if ways.iter().any(|way| way.feed.is_awake()) {
            heard_until = Instant::now();
        } else {
            thread::park_timeout(heard_until.saturating_duration_since(Instant::now()));
        }
        if is_stopped(stop) {
            return Ok(());
        }
    }
    if !has_sound {
        return Err("There is no sound in this file, or it is damaged.".into());
    }
    for way in &mut ways {
        way.finish();
    }
    while !(ways.iter()).all(Way::is_through) && !is_stopped(stop) {
        thread::park_timeout(PAUSE);
    }
    if !is_stopped(stop) {
        // What is left was heard, or nobody is there to hear it.
        ways.iter_mut().for_each(|way| way.ticket = None);
    }
    Ok(())
}

enum Cut {
    /// Nothing is left of the frames, and the clip is still to come.
    Before,
    Inside,
    After,
}

/// Keeps what is inside of a clip, with fades at its edges, and makes it as loud as asked.
struct Cutter {
    /// In frames of the file.
    start: u64,
    end: Option<u64>,
    fade: u64,
    /// Frames of the file read so far.
    at: u64,
    gain: f32,
}

impl Cutter {
    fn new(clip: Clip, rate: u32) -> Cutter {
        let frames = |seconds: f64| (seconds.max(0.0) * f64::from(rate)).round() as u64;
        let start = frames(clip.start_seconds);
        Cutter {
            start,
            end: clip.end_seconds.map(frames).map(|end| end.max(start)),
            fade: frames(EDGE_FADE_SECONDS).max(1),
            at: 0,
            gain: clip.gain,
        }
    }

    fn cut(&mut self, frames: &mut Vec<[f32; 2]>, gain: f32) -> Cut {
        let first = self.at;
        self.at += frames.len() as u64;
        if self.end.is_some_and(|end| first >= end) {
            return Cut::After;
        }
        if self.at <= self.start {
            return Cut::Before;
        }
        if let Some(end) = self.end {
            frames.truncate((end - first).min(frames.len() as u64) as usize);
        }
        let skipped = self.start.saturating_sub(first) as usize;
        frames.drain(..skipped);
        let first = first + skipped as u64;
        // A new gain comes in over the frames, or it would click.
        let (from, step) = (self.gain, (gain - self.gain) / frames.len().max(1) as f32);
        for (index, frame) in frames.iter_mut().enumerate() {
            let at = first + index as u64;
            let mut level = from + step * index as f32;
            if self.start > 0 {
                level *= ((at - self.start) as f32 / self.fade as f32).min(1.0);
            }
            if let Some(end) = self.end {
                level *= ((end - at) as f32 / self.fade as f32).min(1.0);
            }
            *frame = frame.map(|sample| sample * level);
        }
        self.gain = gain;
        Cut::Inside
    }
}

fn is_stopped(stop: &AtomicBool) -> bool {
    stop.load(Relaxed)
}

/// The way of one sound into one feed.
pub(crate) struct Way {
    pub(crate) feed: Arc<Feed>,
    pub(crate) ticket: Option<Ticket>,
    from_rate: u32,
    to_rate: u32,
    /// For the left and the right side, when the rates differ.
    resamplers: Option<[Resampler; 2]>,
    /// Frames that wait for room, from `next` on.
    pub(crate) ready: Vec<[f32; 2]>,
    next: usize,
}

impl Way {
    pub(crate) fn new(feed: Arc<Feed>, from_rate: u32) -> Way {
        Way {
            feed,
            ticket: None,
            from_rate,
            to_rate: from_rate,
            resamplers: None,
            ready: Vec::new(),
            next: 0,
        }
    }

    pub(crate) fn prepare(&mut self, frames: &[[f32; 2]]) {
        self.ready.clear();
        self.next = 0;
        if !self.feed.is_awake() {
            return;
        }
        let rate = self.feed.sample_rate();
        if rate != self.to_rate {
            self.to_rate = rate;
            let new = || Resampler::new(self.from_rate, rate);
            self.resamplers = (rate != self.from_rate).then(|| [new(), new()]);
        }
        let Some(resamplers) = &mut self.resamplers else {
            self.ready.extend_from_slice(frames);
            return;
        };
        for frame in frames {
            feed_and_pull(resamplers, *frame, &mut self.ready);
        }
    }

    /// Hands over what there is room for. False when that wasn't all and the rest has to wait.
    pub(crate) fn pass_on(&mut self) -> bool {
        if self.next == self.ready.len() || !self.feed.is_awake() {
            return true;
        }
        if self.ticket.is_none() {
            self.ticket = self.feed.sit_down();
        }
        let Some(ticket) = self.ticket else {
            return false;
        };
        self.next += self.feed.write(ticket, &self.ready[self.next..]);
        self.next == self.ready.len()
    }

    /// Plays out what the resamplers hold back.
    fn finish(&mut self) {
        let Some(ticket) = self.ticket else {
            return;
        };
        if let Some(resamplers) = &mut self.resamplers {
            self.ready.clear();
            let held_back = resamplers[0].delay_seconds() * f64::from(self.from_rate);
            for _ in 0..held_back.ceil() as usize {
                feed_and_pull(resamplers, [0.0; 2], &mut self.ready);
            }
            // Less than a millisecond, for which there nearly always is room.
            self.feed.write(ticket, &self.ready);
        }
        self.feed.end(ticket);
    }

    fn is_through(&self) -> bool {
        let is_through = |ticket| self.feed.is_through(ticket);
        self.ticket.is_none_or(is_through) || !self.feed.is_awake()
    }
}

/// A sound that is stopped, or whose decoder panicked, fades out.
impl Drop for Way {
    fn drop(&mut self) {
        if let Some(ticket) = self.ticket {
            self.feed.cut(ticket);
        }
    }
}

fn feed_and_pull(resamplers: &mut [Resampler; 2], frame: [f32; 2], to: &mut Vec<[f32; 2]>) {
    let [left, right] = resamplers;
    left.feed(frame[0]);
    right.feed(frame[1]);
    while let (Some(l), Some(r)) = (left.pull(), right.pull()) {
        to.push([l, r]);
    }
}
