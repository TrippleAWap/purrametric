//! Plays files the way the plugin host does, with a clock that runs as fast as the test wants.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::f32::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, sleep};
use std::time::{Duration, Instant};

use sounds::{Clip, Feed, Live, Mixer, News, Peaks, Player, SoundFile, is_supported};

struct CountingAllocator;
thread_local!(static ALLOCATIONS: Cell<u64> = const { Cell::new(0) });

// SAFETY: passes everything on to the system's allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        // SAFETY: promised by our caller.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        // SAFETY: promised by our caller.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

const RATE: u32 = 48_000;
const BLOCK: usize = 480;
/// After a slightly longer one a listener counts as gone, and what waits for it is dropped.
const LONG_PAUSE: Duration = Duration::from_millis(100);

fn file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/files")
        .join(name)
}

/// Writes a WAV file that is gone at the end of the test.
struct Made(PathBuf);

impl Made {
    fn new(name: &str, spec: hound::WavSpec, frames: usize, sample: impl Fn(usize) -> f32) -> Made {
        let path = std::env::temp_dir().join(format!("purrametric-{}-{name}", std::process::id()));
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for at in 0..frames {
            let sample = sample(at);
            for _ in 0..spec.channels {
                match spec.sample_format {
                    hound::SampleFormat::Float => writer.write_sample(sample).unwrap(),
                    hound::SampleFormat::Int => {
                        let most = 2f32.powi(i32::from(spec.bits_per_sample) - 1) - 1.0;
                        writer.write_sample((sample * most) as i32).unwrap();
                    }
                }
            }
        }
        writer.finalize().unwrap();
        Made(path)
    }

    fn level(name: &str, level: f32, seconds: f32) -> Made {
        Made::new(
            name,
            spec(RATE, 2),
            (seconds * RATE as f32) as usize,
            |_| level,
        )
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn spec(sample_rate: u32, channels: u16) -> hound::WavSpec {
    hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    }
}

fn player() -> (Player, Receiver<News>) {
    let (send, news) = mpsc::channel();
    let send = Mutex::new(send);
    let player = Player::new(move |it| {
        let _ = send.lock().unwrap().send(it);
    });
    (player, news)
}

/// Somebody who listens to a feed, one block after the other.
struct Listener {
    mixer: Mixer,
    rate: u32,
    is_mono: bool,
    last_block: Instant,
    /// Between two blocks. A busy PC stops everything now and then.
    longest_pause: Duration,
}

impl Listener {
    fn new(feed: &Arc<Feed>, rate: u32) -> Listener {
        let mut listener = Listener {
            mixer: Mixer::new(feed.clone()),
            rate,
            is_mono: false,
            last_block: Instant::now(),
            longest_pause: Duration::ZERO,
        };
        listener.block(0.0);
        listener
    }

    fn block(&mut self, under: f32) -> [[f32; BLOCK]; 2] {
        self.longest_pause = self.longest_pause.max(self.last_block.elapsed());
        self.last_block = Instant::now();
        let (mut left, mut right) = ([under; BLOCK], [under; BLOCK]);
        (self.mixer).mix(&mut left, &mut right, self.rate, self.is_mono);
        [left, right]
    }

    /// Listens in real time, or as fast as the decoder allows.
    fn hear(&mut self, seconds: f32) -> [Vec<f32>; 2] {
        let mut heard = [Vec::new(), Vec::new()];
        let started = Instant::now();
        for number in 0..(seconds * self.rate as f32) as usize / BLOCK {
            let block = self.block(0.0);
            heard[0].extend(block[0]);
            heard[1].extend(block[1]);
            let due = (number + 1) as f64 * BLOCK as f64 / f64::from(self.rate);
            sleep(Duration::from_secs_f64(due).saturating_sub(started.elapsed()));
        }
        heard
    }
}

fn peak(sound: &[f32]) -> f32 {
    sound
        .iter()
        .fold(0.0, |peak, sample| peak.max(sample.abs()))
}

/// How loud one frequency is, with everything else left out.
fn tone(sound: &[f32], frequency: f32, rate: u32) -> f32 {
    let (mut sine, mut cosine) = (0.0, 0.0);
    for (at, sample) in sound.iter().enumerate() {
        let turn = at as f32 / rate as f32 * frequency * TAU;
        sine += sample * turn.sin();
        cosine += sample * turn.cos();
    }
    f32::hypot(sine, cosine) * 2.0 / sound.len() as f32
}

fn read_all(path: &Path) -> (u32, Vec<[f32; 2]>) {
    let mut file = SoundFile::open(path).unwrap();
    let (mut all, mut some) = (Vec::new(), Vec::new());
    while file.read(&mut some) {
        all.extend_from_slice(&some);
    }
    (file.sample_rate(), all)
}

#[test]
fn every_kind_of_file_is_read() {
    for (name, expected_rate) in [
        ("tone.mp3", 44_100),
        ("tone.ogg", 44_100),
        ("tone.flac", 44_100),
        ("opus.ogg", 48_000),
        ("tone.m4a", 44_100),
        ("tone.wma", 44_100),
    ] {
        let (rate, frames) = read_all(&file(name));
        assert_eq!(rate, expected_rate);
        let off = frames.len().abs_diff(rate as usize / 2);
        assert!(off < 1200, "{name} has {} frames", frames.len());
        let middle = &frames[rate as usize / 10..rate as usize * 2 / 5];
        let side = |side: usize| middle.iter().map(|it| it[side]).collect::<Vec<_>>();
        let (left, right) = (tone(&side(0), 440.0, rate), tone(&side(1), 440.0, rate));
        assert!((left - 0.5).abs() < 0.03, "{name}: {left} on the left");
        assert!((right - 0.25).abs() < 0.02, "{name}: {right} on the right");
    }
}

#[test]
fn wav_files_of_all_sizes_are_read() {
    let ints = [8, 16, 24, 32].map(|bits| (bits, hound::SampleFormat::Int));
    for (bits, format) in ints.into_iter().chain([(32, hound::SampleFormat::Float)]) {
        for channels in [1, 2, 6] {
            let spec = hound::WavSpec {
                channels,
                sample_rate: 22_050,
                bits_per_sample: bits,
                sample_format: format,
            };
            let made = Made::new(&format!("{bits}-{channels}.wav"), spec, 5_000, |_| 0.5);
            let (rate, frames) = read_all(&made.0);
            assert_eq!((rate, frames.len()), (22_050, 5_000));
            let expected = if channels > 2 { 1.0 } else { 0.5 };
            let is_right = |it: &f32| (it - expected).abs() < 0.01;
            assert!(frames.as_flattened().iter().all(is_right), "{spec:?}");
        }
    }
}

#[test]
fn files_that_cannot_be_played_say_why() {
    let reason = |path: &Path| SoundFile::open(path).err().expect("it can't be played");
    assert!(reason(Path::new("nowhere.mp3")).contains("isn't there"));
    assert!(reason(&file("../playing.rs")).contains("unusual kind"));

    let folder = std::env::temp_dir();
    let id = std::process::id();
    let good = ["tone.mp3", "tone.ogg", "tone.flac", "opus.ogg", "tone.m4a"];
    let good = good.map(|name| fs::read(file(name)).unwrap());
    let mut broken: Vec<(&str, Vec<u8>)> = vec![
        ("empty.mp3", Vec::new()),
        ("words.mp3", b"These are only words. ".repeat(500)),
        ("head.wav", b"RIFF\x24\0\0\0WAVEfmt ".to_vec()),
    ];
    let mut random = 7u32;
    let bad = ["bad.mp3", "bad.ogg", "bad.flac", "bad-opus.ogg", "bad.m4a"];
    for (name, bytes) in bad.iter().zip(good) {
        let mut bytes = bytes;
        for at in (60..bytes.len()).step_by(97) {
            random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            bytes[at] = (random >> 24) as u8;
        }
        broken.push((name, bytes));
    }
    for (name, bytes) in broken {
        let path = folder.join(format!("purrametric-{id}-{name}"));
        fs::write(&path, bytes).unwrap();
        let (mut player, news) = player();
        player.press(name, &path, Clip::default(), &[]);
        let next = || news.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next(), News::Started(name.into()));
        let mut last = next();
        if name.starts_with("empty") || name.starts_with("words") || name.starts_with("head") {
            assert!(matches!(last, News::Failed(..)), "{name}: {last:?}");
        }
        if matches!(last, News::Failed(..)) {
            last = next();
        }
        assert_eq!(last, News::Ended(name.into()));
        fs::remove_file(&path).unwrap();
    }
    assert!(is_supported(Path::new("video.mp4")));
    assert!(is_supported(Path::new("a.b.MP3")) && !is_supported(Path::new("mp3")));
}

#[test]
fn a_sound_is_heard_whole_at_every_rate() {
    let frequency = 440.0;
    let sine = |at: usize| 0.5 * (at as f32 / 44_100.0 * frequency * TAU).sin();
    let made = Made::new("whole.wav", spec(44_100, 2), 44_100, sine);
    let play = |rate: u32| {
        let feed = Arc::new(Feed::new(RATE));
        let mut listener = Listener::new(&feed, rate);
        let (mut player, news) = player();
        player.press("it", &made.0, Clip::default(), std::slice::from_ref(&feed));
        let [left, right] = listener.hear(1.5);
        assert_eq!(left, right);
        let start = left.iter().position(|it| it.abs() > 0.01).unwrap();
        let end = left.iter().rposition(|it| it.abs() > 0.01).unwrap();
        let seconds = (end - start) as f32 / rate as f32;
        assert!((seconds - 1.0).abs() < 0.005, "{seconds} s at {rate}");
        assert!(start < rate as usize / 10, "late by {start} at {rate}");
        let sound = &left[start..end];
        // Every tenth has the whole tone, so there was no gap.
        for part in sound.chunks_exact(rate as usize / 11) {
            let level = tone(part, frequency, rate);
            assert!((level - 0.5).abs() < 0.01, "{level} at {rate}");
        }
        let news: Vec<_> = news.try_iter().collect();
        assert_eq!(news, [News::Started("it".into()), News::Ended("it".into())]);
        assert!(feed.is_idle());
    };
    thread::scope(|scope| {
        for rate in [16_000, 44_100, 48_000, 96_000, 192_000] {
            scope.spawn(move || play(rate));
        }
    });
}

#[test]
fn peaks_show_how_loud_a_file_is_along_its_length() {
    let made = Made::new("peaks.wav", spec(RATE, 2), 3 * RATE as usize, |at| {
        if at % 2 == 0 {
            0.1
        } else {
            -0.1 * (1 + at / RATE as usize) as f32
        }
    });
    let peaks = Peaks::read(&made.0, &AtomicBool::new(false))
        .unwrap()
        .unwrap();
    assert_eq!(peaks.seconds, 3.0);
    assert_eq!(peaks.levels.len(), 300);
    assert_eq!(peaks.loudest(0.0, 0.99), 0.1);
    assert_eq!(peaks.loudest(1.0, 1.99), 0.2);
    assert_eq!(peaks.loudest(2.5, 10.0), 0.3);
    assert_eq!(peaks.loudest(5.0, 10.0), 0.0);
    assert!(
        Peaks::read(&made.0, &AtomicBool::new(true))
            .unwrap()
            .is_none()
    );
    assert!(Peaks::read(&file("nothing.wav"), &AtomicBool::new(false)).is_err());
}

#[test]
fn a_clip_plays_only_its_part() {
    // A step up each second, so what is heard tells where in the file it is.
    let made = Made::new("steps.wav", spec(RATE, 2), 3 * RATE as usize, |at| {
        0.1 * (1 + at / RATE as usize) as f32
    });
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    let (mut player, news) = player();
    let clip = Clip {
        start_seconds: 1.0,
        end_seconds: Some(2.0),
        gain: 2.0,
        ..Clip::default()
    };
    player.press("it", &made.0, clip, std::slice::from_ref(&feed));
    let [left, _] = listener.hear(1.5);
    let heard: Vec<_> = left.iter().filter(|it| **it > 0.001).collect();
    let seconds = heard.len() as f32 / RATE as f32;
    assert!((seconds - 1.0).abs() < 0.005, "{seconds} s");
    let middle = heard[heard.len() / 2];
    assert!(
        (middle - 0.4).abs() < 1e-4,
        "the second step, twice as loud: {middle}"
    );
    assert!(*heard[0] < 0.01, "fades in");
    assert!(**heard.last().unwrap() < 0.01, "fades out");
    let news: Vec<_> = news.try_iter().collect();
    assert_eq!(news, [News::Started("it".into()), News::Ended("it".into())]);
}

#[test]
fn a_faster_clip_is_shorter_and_higher() {
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    let (mut player, news) = player();
    let made = Made::new("440.wav", spec(RATE, 2), RATE as usize, |at| {
        sine(at, RATE, 0.5)[0]
    });
    let clip = Clip {
        speed: 2.0,
        ..Clip::default()
    };
    player.press("it", &made.0, clip, std::slice::from_ref(&feed));
    let [left, _] = listener.hear(0.8);
    let heard: Vec<_> = left.iter().copied().filter(|it| it.abs() > 0.001).collect();
    let seconds = heard.len() as f32 / RATE as f32;
    assert!((seconds - 0.5).abs() < 0.01, "{seconds} s");
    let middle = &heard[heard.len() / 4..heard.len() * 3 / 4];
    assert!((tone(middle, 880.0, RATE) - 0.5).abs() < 0.02);
    assert!(news.try_iter().any(|it| it == News::Ended("it".into())));
}

#[test]
fn a_sound_gets_quieter_while_it_plays() {
    let made = Made::level("quieter.wav", 0.5, 3.0);
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    let (mut player, _news) = player();
    player.press("it", &made.0, Clip::default(), std::slice::from_ref(&feed));
    assert_eq!(listener.hear(0.3)[0].last(), Some(&0.5));
    player.set_gain("it", 0.5);
    player.set_gain("another", 0.0);
    // What was decoded before still comes first.
    listener.hear(1.0);
    assert_eq!(listener.hear(0.2)[0].last(), Some(&0.25));
}

#[test]
fn sounds_play_on_top_of_each_other_and_of_the_voice() {
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    let (a, b) = (
        Made::level("a.wav", 0.25, 5.0),
        Made::level("b.wav", 0.125, 5.0),
    );
    let (mut player, _news) = player();
    let feeds = [feed.clone()];
    player.press("a", &a.0, Clip::default(), &feeds);
    player.press("b", &b.0, Clip::default(), &feeds);
    listener.hear(0.2);
    assert_eq!(listener.block(0.5), [[0.875; BLOCK]; 2]);
    assert_eq!(listener.block(0.9), [[1.0; BLOCK]; 2], "never too loud");

    player.press("a", &a.0, Clip::default(), &feeds);
    let [fading, _] = listener.hear(0.1);
    assert_eq!(fading.last(), Some(&0.125), "pressing it again stops it");
    let steps = fading.windows(2).map(|pair| (pair[1] - pair[0]).abs());
    assert!(steps.fold(0.0, f32::max) < 0.01, "no click");

    feed.set_gain(0.5);
    let [quieter, _] = listener.hear(0.1);
    assert_eq!(quieter.last(), Some(&0.0625));
    player.stop_all();
    assert_eq!(listener.hear(0.1)[0].last(), Some(&0.0));
    assert!(feed.is_idle());
}

fn sine(at: usize, rate: u32, level: f32) -> [f32; 2] {
    let sample = (at as f32 / rate as f32 * 440.0 * TAU).sin() * level;
    [sample; 2]
}

#[test]
fn live_sound_is_heard_without_gaps_at_its_own_level() {
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    let from_rate = 44_100;
    let mut live = Live::new(feed, from_rate);
    live.set_gain(0.5);
    let mut heard = Vec::new();
    for block in 0..200 {
        let frames: Vec<_> = (block * 441..(block + 1) * 441)
            .map(|at| sine(at, from_rate, 0.8))
            .collect();
        live.push(&frames);
        heard.extend(listener.block(0.0)[0]);
    }
    let settled = &heard[RATE as usize / 10..];
    assert!((tone(settled, 440.0, RATE) - 0.4).abs() < 0.01);
    for block in settled.chunks(BLOCK) {
        assert!(peak(block) > 0.35, "a gap in what was heard");
    }
}

#[test]
fn live_sound_that_comes_too_fast_stays_close_behind() {
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    let mut live = Live::new(feed, RATE);
    for block in 0..100 {
        for twice in 0..2 {
            let start = (block * 2 + twice) * BLOCK;
            let frames: Vec<_> = (start..start + BLOCK)
                .map(|at| sine(at, RATE, 0.5))
                .collect();
            live.push(&frames);
        }
        listener.block(0.0);
    }
    let mut blocks_until_quiet = 0;
    while peak(&listener.block(0.0)[0]) > 0.0 {
        live.push(&[[0.0; 2]; BLOCK]);
        blocks_until_quiet += 1;
        assert!(blocks_until_quiet < 100);
    }
    let behind = Duration::from_secs_f64((blocks_until_quiet * BLOCK) as f64 / f64::from(RATE));
    assert!(behind <= Duration::from_millis(70), "{behind:?} behind");
}

#[test]
fn a_microphone_with_one_channel_gets_both_sides() {
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    listener.is_mono = true;
    let (mut player, _news) = player();
    player.press("tone", &file("tone.flac"), Clip::default(), &[feed]);
    listener.hear(0.1);
    let [left, right] = listener.hear(0.2);
    assert_eq!(left, right);
    assert!((tone(&left, 440.0, RATE) - 0.375).abs() < 0.02);
}

#[test]
fn many_sounds_make_room_for_new_ones() {
    let made = Made::level("many.wav", 0.01, 5.0);
    let (mut level, mut pause) = (0.0, Duration::ZERO);
    for _ in 0..5 {
        let feed = Arc::new(Feed::new(RATE));
        let mut listener = Listener::new(&feed, RATE);
        let (mut player, _news) = player();
        for number in 0..40 {
            player.press(
                &number.to_string(),
                &made.0,
                Clip::default(),
                std::slice::from_ref(&feed),
            );
            listener.hear(0.02);
        }
        let [left, _] = listener.hear(0.3);
        (level, pause) = (left[left.len() - 1], listener.longest_pause);
        if pause < LONG_PAUSE {
            break;
        }
    }
    assert!(
        (level - 0.08).abs() < 1e-4,
        "eight at once, but {level}, with a pause of {pause:?}"
    );
}

#[test]
fn a_listener_that_is_gone_holds_nobody_up() {
    let made = Made::level("two.wav", 0.5, 3.0);
    let (microphone, ears) = (Arc::new(Feed::new(RATE)), Arc::new(Feed::new(RATE)));
    let mut listener = Listener::new(&microphone, RATE);
    let mut second = Listener::new(&ears, RATE);
    let (mut player, _news) = player();
    player.press("it", &made.0, Clip::default(), &[microphone, ears.clone()]);
    listener.hear(0.1);
    assert_eq!(peak(&second.block(0.0)[0]), 0.5);
    let [left, _] = listener.hear(1.0);
    assert!(left.iter().all(|sample| *sample == 0.5), "a gap");
    // What waited for the second one is too old by now.
    second.block(0.0);
    listener.hear(0.1);
    let [left, _] = second.hear(0.2);
    assert_eq!(left.last(), Some(&0.5), "it gets new sound again");
}

#[test]
fn without_a_listener_a_sound_still_ends_in_time() {
    let made = Made::level("alone.wav", 0.5, 0.6);
    let feed = Arc::new(Feed::new(RATE));
    let (mut player, news) = player();
    let started = Instant::now();
    player.press("it", &made.0, Clip::default(), &[feed]);
    news.recv_timeout(Duration::from_secs(1)).unwrap();
    assert_eq!(
        news.recv_timeout(Duration::from_secs(2)),
        Ok(News::Ended("it".into()))
    );
    let took = started.elapsed().as_secs_f32();
    assert!((0.5..0.9).contains(&took), "{took} s");
}

#[test]
fn a_changed_rate_goes_on_at_the_new_one() {
    let sine = |at: usize| 0.5 * (at as f32 / 48_000.0 * 440.0 * TAU).sin();
    let made = Made::new("rate.wav", spec(48_000, 2), 144_000, sine);
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    let (mut player, _news) = player();
    player.press("it", &made.0, Clip::default(), &[feed]);
    listener.hear(0.3);
    listener.rate = 16_000;
    listener.hear(0.2);
    let [left, _] = listener.hear(0.3);
    assert!((tone(&left, 440.0, 16_000) - 0.5).abs() < 0.02);
}

#[test]
fn the_thread_with_the_sound_never_allocates() {
    let feed = Arc::new(Feed::new(RATE));
    let mut listener = Listener::new(&feed, RATE);
    let (mut player, _news) = player();
    player.press(
        "a",
        &file("tone.mp3"),
        Clip::default(),
        std::slice::from_ref(&feed),
    );
    player.press("b", &file("tone.ogg"), Clip::default(), &[feed]);
    let before = ALLOCATIONS.get();
    let mut loudest = 0.0f32;
    for _ in 0..80 {
        loudest = loudest.max(peak(&listener.block(0.0)[0]));
        sleep(Duration::from_millis(10));
    }
    assert_eq!(ALLOCATIONS.get(), before);
    assert!(loudest > 0.5);
}
