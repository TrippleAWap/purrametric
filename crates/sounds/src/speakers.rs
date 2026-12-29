//! Plays sounds on the default output. That is only open while there are any.

use std::io;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chain::Flow;
use devices::stream::{CHANNELS, Playback, SAMPLE_RATE};
use devices::{AudioPriority, Com};
use link::{Event, Wait};
use windows::core::Result as WindowsResult;

use crate::{Feed, Mixer};

/// How long opening an output may take before the sound starts without it.
const TIME_TO_OPEN: Duration = Duration::from_millis(1500);
/// Pauses between sounds aren't worth closing the output for.
const LINGER: Duration = Duration::from_secs(3);
/// How often to look whether the user has chosen another output.
const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// An output that fetches nothing for this long has stopped without saying so.
const PATIENCE_MS: u32 = 2000;

pub struct Speakers {
    feed: Arc<Feed>,
    wake: Arc<Event>,
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Speakers {
    /// Plays nothing while the default output is the other end of `microphone`, as with a virtual
    /// cable: the sounds would arrive there twice.
    pub fn open(microphone: Option<&str>) -> io::Result<Speakers> {
        let feed = Arc::new(Feed::new(SAMPLE_RATE));
        let (wake, stop) = (Arc::new(Event::new()?), Arc::new(Event::new()?));
        let listener = Listener {
            microphone: microphone.map(str::to_owned),
            mixer: Mixer::new(feed.clone()),
            feed: feed.clone(),
            wake: wake.clone(),
            stop: stop.clone(),
        };
        let thread = thread::Builder::new()
            .name("speakers".into())
            .spawn(move || listener.run())?;
        Ok(Speakers {
            feed,
            wake,
            stop,
            thread: Some(thread),
        })
    }

    pub fn feed(&self) -> &Arc<Feed> {
        &self.feed
    }

    /// Call before a sound starts, so it waits for the output to open.
    pub fn expect_sound(&self) {
        self.feed.expect_listener(TIME_TO_OPEN);
        self.wake.set();
    }
}

impl Drop for Speakers {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        self.feed.give_up();
    }
}

struct Listener {
    microphone: Option<String>,
    feed: Arc<Feed>,
    mixer: Mixer,
    wake: Arc<Event>,
    stop: Arc<Event>,
}

enum End {
    Stopped,
    NothingPlays,
    OtherOutput,
}

impl Listener {
    fn run(mut self) {
        let _com = Com::start();
        let _priority = AudioPriority::take();
        while let Ok(Wait::Set(1)) = Event::wait_any(&[&self.stop, &self.wake], None) {
            loop {
                match self.play() {
                    Ok(End::Stopped) => return,
                    Ok(End::NothingPlays) => break,
                    Ok(End::OtherOutput) => {}
                    Err(problem) => {
                        // The next sound tries again.
                        eprintln!("The sounds can't be played here: {problem}");
                        break;
                    }
                }
            }
            self.feed.give_up();
        }
    }

    fn play(&mut self) -> WindowsResult<End> {
        let Some(output) = devices::default_device(Flow::Playback) else {
            return Ok(End::NothingPlays);
        };
        if self.is_heard_by_microphone(&output) {
            return Ok(End::NothingPlays);
        }
        let mut playback = Playback::open(&output)?;
        // Windows fetches one period at a time, and the second is for waking up late.
        let reserve = playback.period_frames()? as usize * 2;
        let mut block = vec![0.0; reserve * CHANNELS];
        let mut sides = [vec![0.0; reserve], vec![0.0; reserve]];
        self.fill(&mut playback, &mut block, &mut sides)?;
        playback.start()?;
        let mut last_sound = Instant::now();
        let mut looked_at = Instant::now();
        loop {
            let events = [&*self.stop, playback.fetched(), &self.wake];
            match Event::wait_any(&events, Some(PATIENCE_MS)) {
                Ok(Wait::Set(2)) => last_sound = Instant::now(),
                Ok(Wait::Set(1)) => self.fill(&mut playback, &mut block, &mut sides)?,
                Ok(Wait::TimedOut) => return Ok(End::NothingPlays),
                _ => return Ok(End::Stopped),
            }
            if !self.feed.is_idle() {
                last_sound = Instant::now();
            } else if last_sound.elapsed() > LINGER {
                return Ok(End::NothingPlays);
            }
            if looked_at.elapsed() > LOOK_AGAIN {
                looked_at = Instant::now();
                if devices::default_device(Flow::Playback).as_ref() != Some(&output) {
                    return Ok(End::OtherOutput);
                }
            }
        }
    }

    fn fill(
        &mut self,
        playback: &mut Playback,
        block: &mut [f32],
        [left, right]: &mut [Vec<f32>; 2],
    ) -> WindowsResult<()> {
        let waiting = playback.queued()?.in_buffer as usize;
        let frames = left.len().saturating_sub(waiting);
        let (left, right) = (&mut left[..frames], &mut right[..frames]);
        left.fill(0.0);
        right.fill(0.0);
        self.mixer.mix(left, right, SAMPLE_RATE, false);
        let block = &mut block[..frames * CHANNELS];
        let (pairs, _) = block.as_chunks_mut::<CHANNELS>();
        for ((pair, left), right) in pairs.iter_mut().zip(left).zip(right) {
            *pair = [*left, *right];
        }
        playback.write(block)?;
        Ok(())
    }

    fn is_heard_by_microphone(&self, output: &str) -> bool {
        let Some(microphone) = &self.microphone else {
            return false;
        };
        let cables = devices::cables().unwrap_or_default();
        (cables.iter()).any(|cable| cable.recording == *microphone && cable.takes(output))
    }
}
