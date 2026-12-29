//! Most of these play into virtual devices, so they only run when asked for:
//!
//! `tools/remote.sh test -p purrametric-host -- --ignored --test-threads 1 --nocapture route`
//!
//! What Steam's speakers play stands in for the microphone, and Steam's virtual microphone for the
//! cable. The tests refuse to start while anybody uses either.

use std::f64::consts::TAU;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread::sleep;

use chain::{Band, FilterKind};
use devices::stream::{CHANNELS, Packet, Playback, SAMPLE_RATE, now};
use dsp::{Sound, Stretch};
use link::{Live, SettingsFile, Tap};

use super::*;

const RATE: f64 = SAMPLE_RATE as f64;
const FREQUENCY: f64 = 440.0;
const LEVEL: f64 = 0.05;
const NOBODY: &str = "{0.0.1.00000000}.{00000000-1234-4f0e-9d3e-0123456789ab}";

#[derive(Clone, Default)]
pub struct FakePlaces {
    pub cables: Vec<Cable>,
    output: Arc<Mutex<Option<String>>>,
    log: Arc<Mutex<Log>>,
    /// How much faster the microphone's clock seems to run.
    skew: f64,
}

#[derive(Default)]
pub struct Log {
    delays: Vec<f64>,
    waits: Vec<f64>,
    /// How long the sound at each gap had waited to be played.
    waits_at_gaps: Vec<f64>,
    gaps: u32,
}

impl FakePlaces {
    pub fn output(&self) -> Option<String> {
        self.output.lock().unwrap().clone()
    }

    pub fn probe(&self) -> Probe {
        Probe {
            log: self.log.clone(),
            clock: Clock {
                stretch: Stretch::new(),
                skew: self.skew,
                sound: Vec::new(),
            },
        }
    }
}

pub struct Probe {
    pub log: Arc<Mutex<Log>>,
    pub clock: Clock,
}

/// Sits right behind the microphone and makes its clock run faster.
pub struct Clock {
    stretch: Stretch,
    skew: f64,
    sound: Vec<f32>,
}

impl Clock {
    pub fn recorded<'a>(&'a mut self, packet: Packet<'a>) -> Packet<'a> {
        if self.skew == 0.0 {
            return packet;
        }
        self.sound.clear();
        let sound = &mut self.sound;
        (self.stretch).process(packet.sound, 1.0 / (1.0 + self.skew), |frame| {
            sound.extend(frame);
        });
        Packet {
            sound: &self.sound,
            ..packet
        }
    }
}

impl Log {
    pub fn played(&mut self, waited: f64, delay: Option<f64>, gaps: u32) {
        self.waits.push(waited);
        if gaps > self.gaps {
            self.waits_at_gaps.push(waited);
        }
        self.delays.extend(delay);
        self.gaps = gaps;
    }
}

struct Background {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Background {
    fn start(work: impl FnOnce(&AtomicBool) + Send + 'static) -> Background {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = std::thread::spawn(move || {
            let _com = Com::start();
            let _priority = flow::Priority::raise();
            work(&stopped);
        });
        Background {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.thread.take().map(JoinHandle::join);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Signal {
    /// On the left, with a tick every second on the right.
    Tone,
    Hiss,
}

fn play_signal(device: &str, signal: Signal) -> Background {
    let mut playback = Playback::open(device).unwrap();
    Background::start(move |stop| {
        let mut waiting = Vec::new();
        let mut position = 0u64;
        let mut is_started = false;
        let mut random = 1u32;
        while !stop.load(Ordering::Relaxed) {
            while waiting.len() < SAMPLE_RATE as usize / 10 * CHANNELS {
                let tone = LEVEL * (position as f64 / RATE * FREQUENCY * TAU).sin();
                let tick = if position % u64::from(SAMPLE_RATE) < 4 {
                    0.2
                } else {
                    0.0
                };
                random = random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let hiss = LEVEL as f32 * (random as f32 / u32::MAX as f32 - 0.5);
                waiting.extend(match signal {
                    Signal::Tone => [tone as f32, tick],
                    Signal::Hiss => [hiss; 2],
                });
                position += 1;
            }
            let written = playback.write(&waiting).unwrap();
            waiting.drain(..written * CHANNELS);
            if !is_started {
                playback.start().unwrap();
                is_started = true;
            }
            sleep(Duration::from_millis(10));
        }
    })
}

#[derive(Default)]
struct Heard {
    seconds: f64,
    level: f32,
    /// Times at which the tone wasn't a tone.
    flaws: Vec<f64>,
    ticks: Vec<f64>,
}

/// Listens to what a playback device is given.
fn listen(device: &str) -> (Background, Arc<Mutex<Heard>>) {
    let heard = Arc::new(Mutex::new(Heard::default()));
    let results = heard.clone();
    let mut capture = Capture::open(device).unwrap();
    let background = Background::start(move |stop| {
        capture.start().unwrap();
        // Each sample of a pure tone follows from the two before it.
        let echo = (2.0 * (TAU * FREQUENCY / RATE).cos()) as f32;
        let mut last = [0.0f32; 2];
        let mut quiet_until = 0.0;
        while !stop.load(Ordering::Relaxed) {
            capture.ready().wait(100);
            let mut heard = results.lock().unwrap();
            let read = capture.read(|packet| {
                let mut peak = 0.0f32;
                for (i, frame) in packet.sound.as_chunks::<CHANNELS>().0.iter().enumerate() {
                    let at = packet.recorded_at + i as f64 / RATE;
                    peak = peak.max(frame[0].abs());
                    if (frame[0] - echo * last[1] + last[0]).abs() > 0.01 * LEVEL as f32 {
                        heard.flaws.push(at);
                    }
                    last = [last[1], frame[0]];
                    if frame[1] > 0.05 && at > quiet_until {
                        heard.ticks.push(at);
                        quiet_until = at + 0.5;
                    }
                }
                heard.level = peak;
                heard.seconds += packet.sound.len() as f64 / CHANNELS as f64 / RATE;
            });
            read.unwrap();
        }
    });
    (background, heard)
}

struct Stage {
    microphone: String,
    places: FakePlaces,
    _com: Com,
}

impl Stage {
    fn new() -> Stage {
        let com = Com::start();
        let folder = std::env::temp_dir().join("purrametric-route-test");
        // SAFETY: these tests run one after the other, and nothing else reads this meanwhile.
        unsafe { std::env::set_var("ProgramData", folder) };
        let find = |flow, name: &str| {
            let device = (devices::list().unwrap().into_iter())
                .find(|device| device.flow == flow && device.name.contains(name))
                .expect("needs Steam's virtual devices");
            let is_free = !device.is_default
                && !devices::is_default_output(&device.id)
                && !devices::is_used_by_others(&device.id).unwrap();
            assert!(is_free, "{name} is in use");
            device.id
        };
        let cable = Cable {
            playback: find(Direction::Playback, "Steam Streaming Microphone"),
            other_playback: Vec::new(),
            recording: find(Direction::Recording, "Steam Streaming Microphone"),
            microphone_name: "Test".into(),
        };
        Stage {
            microphone: find(Direction::Playback, "Steam Streaming Speakers"),
            places: FakePlaces {
                cables: vec![cable],
                ..FakePlaces::default()
            },
            _com: com,
        }
    }

    fn cable(&self) -> &Cable {
        &self.places.cables[0]
    }

    fn start(&self, microphone: &str, job: Job) -> (Router, mpsc::Receiver<Routing>) {
        let (send, reports) = mpsc::channel();
        let places = Places {
            fake: Some(self.places.clone()),
        };
        let report = move |routing| {
            println!("{routing:?}");
            let _ = send.send(routing);
        };
        let plugins = RackAudio::default();
        let board = BoardAudio::default();
        let router = Router::start_at(places, microphone, job, plugins, board, report).unwrap();
        (router, reports)
    }

    fn set_output(&self, id: Option<&str>) {
        *self.places.output.lock().unwrap() = id.map(str::to_owned);
    }

    fn write_settings(&self, sound: &Sound) {
        let key = link::virtual_key(&self.microphone);
        SettingsFile::open_or_create(&key).unwrap().write(sound);
    }
}

fn next(reports: &mpsc::Receiver<Routing>) -> Routing {
    reports
        .recv_timeout(Duration::from_secs(8))
        .expect("no report")
}

fn feed(monitor: bool) -> Job {
    Job::FeedCable {
        cable: None,
        monitor,
    }
}

fn cpu_seconds() -> f64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: valid places to write to.
    unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user) }.unwrap();
    let total = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    (total(kernel) + total(user)) as f64 / 1e7
}

/// Another process that records, as an app would.
struct App(Child);

impl App {
    fn records_from(device: &str) -> App {
        let program = std::env::current_exe().unwrap();
        let mut command = Command::new(program);
        command.args(["--ignored", "--exact", "route::tests::be_an_app"]);
        App(command.env("RECORD_FROM", device).spawn().unwrap())
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "part of another test"]
fn be_an_app() {
    let Ok(device) = std::env::var("RECORD_FROM") else {
        return;
    };
    let _com = Com::start();
    let mut capture = Capture::open(&device).unwrap();
    capture.start().unwrap();
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(60) {
        capture.ready().wait(1000);
        capture.read(|_| {}).unwrap();
    }
}

/// `SECONDS` and `SKEW_PPM` change how long it runs and how far the clocks are apart.
#[test]
#[ignore = "plays into virtual devices"]
fn sound_arrives_whole_and_on_time() {
    let number =
        |name: &str, usual: f64| std::env::var(name).map_or(usual, |value| value.parse().unwrap());
    let seconds = number("SECONDS", 30.0);
    let mut stage = Stage::new();
    stage.places.skew = number("SKEW_PPM", 200.0) * 1e-6;
    let noise = std::env::var("NOISE").is_ok().then_some(1.0);
    stage.write_settings(&Sound::new(noise, false, 0.0, false, &[]));
    let signal = play_signal(&stage.microphone, Signal::Tone);
    let (_source, before) = listen(&stage.microphone);
    let (_target, after) = listen(&stage.cable().playback);

    let cpu_before = cpu_seconds();
    sleep(Duration::from_secs(5));
    let cpu_of_test = (cpu_seconds() - cpu_before) / 5.0;
    let (router, reports) = stage.start(&stage.microphone, feed(true));
    stage.set_output(None);
    while next(&reports) == Routing::Waiting {}
    sleep(Duration::from_secs(5));
    let (steady_from, cpu_before) = (now(), cpu_seconds());
    let blocks_before = stage.places.log.lock().unwrap().delays.len();
    let mut load = (0.0f32, 0.0f32);
    let live = Live::open(link::Scope::Session, &link::device_key(&stage.microphone)).unwrap();
    for _ in 0..(seconds * 10.0) as u32 {
        sleep(Duration::from_millis(100));
        load = (load.0 + live.load(), load.1.max(live.load()));
    }
    let cpu = (cpu_seconds() - cpu_before) / seconds - cpu_of_test;
    let steady_until = now();
    drop(router);
    drop(signal);

    let log = stage.places.log.lock().unwrap();
    let mut delays = log.delays[blocks_before..].to_vec();
    delays.sort_by(f64::total_cmp);
    let at = |share: f64| delays[((delays.len() - 1) as f64 * share) as usize] * 1e3;
    println!(
        "delay {:.2} / {:.2} / {:.2} / {:.2} / {:.2} ms (min, 1%, half, 99%, max), {} gaps",
        at(0.0),
        at(0.01),
        at(0.5),
        at(0.99),
        at(1.0),
        log.gaps
    );
    let mut waits = log.waits.clone();
    waits.sort_by(f64::total_cmp);
    let usual = waits[waits.len() / 2];
    println!(
        "sound came late by at most {:.1} ms",
        (waits[waits.len() - 1] - usual) * 1e3
    );
    for wait in &log.waits_at_gaps {
        println!(
            "a gap with sound that came {:.1} ms late",
            (wait - usual) * 1e3
        );
    }
    let (before, after) = (before.lock().unwrap(), after.lock().unwrap());
    let travels: Vec<f64> = (after.ticks.iter())
        .filter(|tick| **tick > steady_from && **tick < steady_until)
        .filter_map(|tick| {
            before
                .ticks
                .iter()
                .rev()
                .find(|from| *from < tick)
                .map(|from| tick - from)
        })
        .collect();
    let least = travels.iter().copied().fold(f64::INFINITY, f64::min) * 1e3;
    let most = travels.iter().copied().fold(0.0, f64::max) * 1e3;
    println!("{} ticks took {least:.2} to {most:.2} ms", travels.len());
    let flaws = |heard: &Heard| {
        let mut times: Vec<f64> = (heard.flaws.iter().copied())
            .filter(|at| *at > steady_from && *at < steady_until)
            .collect();
        times.dedup_by(|a, b| *a - *b < 0.05);
        times.len()
    };
    let (own, after) = (flaws(&before), flaws(&after));
    println!("{own} flaws in the source, {after} in the result, in {seconds} s");
    println!(
        "{:.2} % of a core, a block takes {:.2} % of its time, at most {:.2} %",
        cpu * 100.0,
        load.0 / seconds as f32 * 10.0,
        load.1 * 100.0
    );
    assert!(after <= own, "sound got lost on the way");
}

#[test]
#[ignore = "plays into virtual devices"]
fn starts_and_stops_with_the_app_and_follows_the_settings() {
    let stage = Stage::new();
    stage.write_settings(&Sound::default());
    let (router, reports) = stage.start(&stage.microphone, feed(false));
    assert_eq!(next(&reports), Routing::Waiting);
    let cpu_before = cpu_seconds();
    sleep(Duration::from_secs(5));
    let cpu = (cpu_seconds() - cpu_before) / 5.0;
    println!("{:.2} % of a core while waiting", cpu * 100.0);
    assert!(!devices::is_used_by_others(&stage.microphone).unwrap());

    let tone = play_signal(&stage.microphone, Signal::Tone);
    let (_target, heard) = listen(&stage.cable().playback);
    let level = || heard.lock().unwrap().level;
    let asked = Instant::now();
    let app = App::records_from(&stage.cable().recording);
    assert_eq!(next(&reports), Routing::Running);
    println!("running {:?} after the app was started", asked.elapsed());
    sleep(Duration::from_secs(2));
    println!("level {}", level());
    assert!((level() - LEVEL as f32).abs() < 0.002);

    let live = Live::open(link::Scope::Session, &link::device_key(&stage.microphone)).unwrap();
    let peak = |tap| {
        let mut sound = [0.0; 4800];
        live.read_tap(tap, &mut sound);
        sound.iter().fold(0.0f32, |peak, s| peak.max(s.abs()))
    };
    stage.write_settings(&Sound::new(None, false, -20.0, false, &[]));
    sleep(Duration::from_millis(500));
    println!(
        "level {} with 20 dB less, taps {} and {}",
        level(),
        peak(Tap::Before),
        peak(Tap::After)
    );
    assert!((level() - 0.1 * LEVEL as f32).abs() < 0.001);
    assert!(peak(Tap::Before) > 5.0 * peak(Tap::After));

    let boost = Band::new(FilterKind::Bell, FREQUENCY as f32, 12.0, 1.0);
    stage.write_settings(&Sound::new(None, false, 0.0, false, &[boost]));
    sleep(Duration::from_millis(500));
    println!("level {} with 12 dB more there", level());
    assert!((level() / LEVEL as f32 - 3.98).abs() < 0.1);

    drop(tone);
    let _hiss = play_signal(&stage.microphone, Signal::Hiss);
    stage.write_settings(&Sound::default());
    sleep(Duration::from_secs(1));
    let noisy = level();
    stage.write_settings(&Sound::new(Some(1.0), false, 0.0, false, &[]));
    sleep(Duration::from_secs(3));
    println!("level {} without noise, {noisy} with it", level());
    assert!(level() < 0.5 * noisy);

    let ended = Instant::now();
    drop(app);
    assert_eq!(next(&reports), Routing::Waiting);
    println!("waiting {:?} after the app ended", ended.elapsed());
    assert!(ended.elapsed() > LINGER);
    assert!(!live.is_in_use());
    let app = App::records_from(&stage.cable().recording);
    assert_eq!(next(&reports), Routing::Running);
    let ended = Instant::now();
    drop(router);
    println!("stopped in {:?}", ended.elapsed());
    assert!(ended.elapsed() < Duration::from_millis(500));
    drop(app);
}

/// Uses the cable people would get, if there is one and nobody uses it.
#[test]
#[ignore = "plays into an installed virtual cable"]
fn an_installed_cable_passes_the_sound_on() {
    let mut stage = Stage::new();
    let cables = devices::cables().unwrap();
    let cable = cables.first().expect("needs a virtual cable").clone();
    for end in cable.playback_ends().chain([cable.recording.as_str()]) {
        let is_free = !devices::is_default_output(end) && !devices::is_used_by_others(end).unwrap();
        assert!(is_free, "the cable is in use");
    }
    stage.places.cables = vec![cable.clone()];
    stage.write_settings(&Sound::default());
    let _signal = play_signal(&stage.microphone, Signal::Tone);
    let (_source, before) = listen(&stage.microphone);
    let (_target, after) = listen(&cable.recording);
    let (router, reports) = stage.start(&stage.microphone, feed(true));
    next(&reports);
    sleep(Duration::from_secs(8));
    let steady_from = now();
    sleep(Duration::from_secs(12));
    drop(router);
    let (before, after) = (before.lock().unwrap(), after.lock().unwrap());
    let ticks = after.ticks.iter().filter(|tick| **tick > steady_from);
    for tick in ticks {
        let from = before.ticks.iter().rev().find(|from| *from < tick);
        println!("{:.1} ms", (tick - from.unwrap()) * 1e3);
    }
    let flaws = (after.flaws.iter()).filter(|at| **at > steady_from && **at < now() - 0.5);
    println!("{} samples off", flaws.count());
    assert!(after.ticks.iter().any(|tick| *tick > steady_from));
}

/// Only to look at who uses it.
fn another_recording_device(id: &str) -> String {
    let mut devices = devices::list().unwrap().into_iter();
    let other = devices.find(|it| it.flow == Direction::Recording && it.id != id);
    other.expect("needs another recording device").id
}

/// Steam's microphone garbles sound, because its two ends have different formats, but its clock
/// and its packets are those of a device that records.
#[test]
#[ignore = "plays into virtual devices"]
fn a_mono_recording_device_with_another_rate_works() {
    let mut stage = Stage::new();
    stage.write_settings(&Sound::default());
    let microphone = stage.cable().recording.clone();
    let source = stage.cable().playback.clone();
    stage.places.cables = vec![Cable {
        playback: stage.microphone.clone(),
        other_playback: Vec::new(),
        recording: another_recording_device(&microphone),
        microphone_name: "Test".into(),
    }];
    let _signal = play_signal(&source, Signal::Hiss);
    let (_target, heard) = listen(&stage.cable().playback);
    let (router, reports) = stage.start(&microphone, feed(true));
    next(&reports);
    sleep(Duration::from_secs(5));
    let gaps = stage.places.log.lock().unwrap().gaps;
    sleep(Duration::from_secs(20));
    drop(router);
    let log = stage.places.log.lock().unwrap();
    let steady = &log.delays[500..];
    let least = steady.iter().copied().fold(f64::INFINITY, f64::min) * 1e3;
    let most = steady.iter().copied().fold(0.0, f64::max) * 1e3;
    let level = heard.lock().unwrap().level;
    println!(
        "delay {least:.2} to {most:.2} ms, {} gaps, level {level}",
        log.gaps - gaps
    );
    assert!(log.gaps - gaps < 4);
    assert!(level > 0.0);
}

#[test]
#[ignore = "plays into virtual devices"]
fn monitoring_follows_the_output() {
    let stage = Stage::new();
    let _signal = play_signal(&stage.microphone, Signal::Tone);
    let (_target, heard) = listen(&stage.cable().playback);
    let (router, reports) = stage.start(&stage.microphone, Job::Monitor);
    assert!(matches!(next(&reports), Routing::Failed { .. }));
    stage.set_output(Some(&stage.cable().playback));
    assert_eq!(next(&reports), Routing::Running);
    sleep(Duration::from_secs(2));
    assert!((heard.lock().unwrap().level - LEVEL as f32).abs() < 0.002);
    stage.set_output(None);
    assert!(matches!(next(&reports), Routing::Failed { .. }));
    drop(router);
}

/// Listening in goes back into the stand-in for the microphone here, so it has to be very quiet.
#[test]
#[ignore = "plays into virtual devices"]
fn the_virtual_microphone_goes_on_without_an_ear() {
    let stage = Stage::new();
    stage.write_settings(&Sound::new(None, false, -40.0, false, &[]));
    let _signal = play_signal(&stage.microphone, Signal::Tone);
    let (_target, heard) = listen(&stage.cable().playback);
    let is_whole = || (heard.lock().unwrap().level / LEVEL as f32 - 0.01).abs() < 0.002;

    stage.set_output(Some(&stage.microphone));
    let (router, reports) = stage.start(&stage.microphone, feed(true));
    assert_eq!(next(&reports), Routing::Running);
    sleep(Duration::from_secs(2));
    assert!(is_whole());
    stage.set_output(None);
    assert!(matches!(next(&reports), Routing::Failed { .. }));
    assert!(is_whole());
    stage.set_output(Some(&stage.microphone));
    assert_eq!(next(&reports), Routing::Running);
    sleep(Duration::from_secs(2));
    assert!(is_whole());
    assert!(stage.places.log.lock().unwrap().gaps < 4);
    drop(router);
}

#[test]
#[ignore = "needs virtual devices"]
fn says_what_is_missing() {
    let mut stage = Stage::new();
    let reason = |stage: &Stage, microphone: &str, job| match next(&stage.start(microphone, job).1)
    {
        Routing::Failed { reason } => reason,
        other => panic!("{other:?}"),
    };
    let microphone = stage.microphone.clone();
    let cable = stage.cable().clone();
    assert_eq!(reason(&stage, NOBODY, feed(false)), MICROPHONE_GONE);
    assert_eq!(reason(&stage, "nonsense", Job::Monitor), MICROPHONE_GONE);
    let gone = Job::FeedCable {
        cable: Some("not there".into()),
        monitor: false,
    };
    assert_eq!(reason(&stage, &microphone, gone), CABLE_GONE);
    let round = Job::FeedCable {
        cable: Some(cable.playback.clone()),
        monitor: false,
    };
    assert_eq!(
        reason(&stage, &cable.recording, round),
        CABLE_IS_THIS_MICROPHONE
    );
    stage.set_output(Some(&cable.playback));
    assert_eq!(reason(&stage, &microphone, feed(false)), CABLE_IS_OUTPUT);
    assert_eq!(
        reason(&stage, &cable.recording, Job::Monitor),
        OUTPUT_IS_THIS_MICROPHONE
    );
    stage.set_output(None);
    stage.places.cables[0].playback = NOBODY.into();
    assert_eq!(reason(&stage, &microphone, feed(true)), CABLE_GONE);
    stage.places.cables.clear();
    assert_eq!(reason(&stage, &microphone, feed(false)), NO_CABLE);
}

/// Nothing plays on the stand-in for the microphone, so nothing comes from it either.
#[test]
#[ignore = "needs virtual devices"]
fn a_microphone_that_brings_nothing_is_not_called_running() {
    let stage = Stage::new();
    stage.write_settings(&Sound::default());
    stage.set_output(Some(&stage.cable().playback));
    let silent = Routing::Failed {
        reason: MICROPHONE_SILENT.into(),
    };
    let (router, reports) = stage.start(&stage.microphone, Job::Monitor);
    assert_eq!(next(&reports), silent);
    drop(router);
    stage.set_output(None);
    let (_router, reports) = stage.start(&stage.microphone, feed(true));
    assert_eq!(next(&reports), silent);
}

/// The microphone is the end of one cable, whose other end is the output, and feeds another cable.
#[test]
#[ignore = "needs virtual devices"]
fn listening_never_goes_round_through_a_second_cable() {
    let mut stage = Stage::new();
    let own = stage.cable().clone();
    let fed = Cable {
        playback: stage.microphone.clone(),
        recording: another_recording_device(&own.recording),
        ..own.clone()
    };
    stage.microphone = own.recording.clone();
    stage.write_settings(&Sound::new(None, false, -40.0, false, &[]));
    stage.set_output(Some(&own.playback));
    stage.places.cables = vec![fed, own.clone()];
    let (_router, reports) = stage.start(&own.recording, feed(true));
    let Routing::Failed { reason } = next(&reports) else {
        panic!("listens to itself");
    };
    assert!(reason.ends_with(OUTPUT_IS_THIS_MICROPHONE), "{reason}");
}
