//! Runs the host as the window does and stands in for the audio engine, so sounds go the whole way
//! from a button to the microphone.

use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use chain::message::{Report, Request, SoundboardSettings, read_line, write_line};
use chain::{Flow, Route};
use link::{Live, LiveShape, PluginSend, Scope};

const RATE: u32 = 48_000;
const FRAMES: usize = 480;
/// After a slightly longer one the host takes the microphone for gone and drops what waits for it.
const LONG_PAUSE: Duration = Duration::from_millis(100);
/// What the microphone brings all the time.
const VOICE: f32 = 0.125;

struct Host {
    child: Child,
    requests: Option<ChildStdin>,
    reports: Receiver<Report>,
    device: String,
}

impl Host {
    fn start(name: &str) -> Host {
        let mut child = Command::new(env!("CARGO_BIN_EXE_purrametric-host"))
            .args(["host", "--session"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let (send, reports) = mpsc::channel();
        thread::spawn(move || {
            let mut output = BufReader::new(output);
            while let Some(report) = read_line(&mut output) {
                let _ = send.send(report);
            }
        });
        Host {
            requests: child.stdin.take(),
            child,
            reports,
            device: format!("test-{name}-{}", std::process::id()),
        }
    }

    fn send(&mut self, request: &Request) {
        write_line(self.requests.as_mut().unwrap(), request).unwrap();
    }

    fn run(&mut self, gain: Option<f32>) {
        let request = Request::Run {
            device: self.device.clone(),
            flow: Flow::Recording,
            plugins: Vec::new(),
            route: Route::default(),
            monitor: false,
            // Nobody wants to hear a test on their speakers.
            soundboard: gain.map(|gain| SoundboardSettings {
                gain,
                listen: false,
            }),
            apps: Vec::new(),
        };
        self.send(&request);
    }

    fn press(&mut self, sound: &str, path: &Path) {
        self.send(&Request::PressSound {
            sound: sound.into(),
            path: path.to_owned(),
            start_seconds: 0.0,
            end_seconds: None,
            gain: 1.0,
            speed: 1.0,
        });
    }

    fn next(&self) -> Report {
        (self.reports)
            .recv_timeout(Duration::from_secs(10))
            .expect("no report")
    }

    /// Closes the pipe, as the window does, and waits for the end.
    fn stop(mut self) {
        self.requests = None;
        assert!(self.child.wait().unwrap().success());
    }
}

/// The audio engine's side of a microphone that is in use.
struct Microphone {
    live: Live,
    send: PluginSend,
    channels: usize,
    next: Instant,
    /// Between two blocks of the last recording. A busy PC stops everything now and then.
    longest_pause: Duration,
}

impl Microphone {
    fn start(host: &Host, channels: usize) -> Microphone {
        let live = Live::create(Scope::Session, &link::device_key(&host.device)).unwrap();
        let shape = LiveShape {
            sample_rate: RATE,
            channels: channels as u32,
        };
        assert!(live.claim(1, shape));
        Microphone {
            live,
            send: PluginSend::new(FRAMES, f64::from(RATE)),
            channels,
            next: Instant::now(),
            longest_pause: Duration::ZERO,
        }
    }

    /// The first channel of what programs record during this time.
    fn record(&mut self, seconds: f32) -> Vec<f32> {
        let mut recorded = Vec::new();
        self.longest_pause = Duration::ZERO;
        // Blocks missed while nobody recorded are gone, as with a real microphone, and not made up
        // for all at once.
        self.next = self.next.max(Instant::now());
        let mut last = Instant::now();
        for _ in 0..(seconds * 100.0) as usize {
            self.longest_pause = self.longest_pause.max(last.elapsed());
            last = Instant::now();
            let mut sound = vec![VOICE; FRAMES * self.channels];
            (self.send).process(&self.live, true, &mut sound, self.channels);
            recorded.extend(sound.chunks_exact(self.channels).map(|frame| frame[0]));
            self.next += Duration::from_millis(10);
            thread::sleep(self.next.saturating_duration_since(Instant::now()));
        }
        recorded
    }

    /// Until the host answers, which makes the sound come out a block later.
    fn wait_for_host(&mut self) {
        for _ in 0..100 {
            self.record(0.1);
            let mut sound = vec![0.0; FRAMES * self.channels];
            (self.send).process(&self.live, true, &mut sound, self.channels);
            if sound[(FRAMES - 1) * self.channels] != 0.0 {
                self.record(0.1);
                return;
            }
        }
        panic!("the host never answers");
    }
}

fn tone(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/sounds/tests/files")
        .join(name)
}

/// How loud 440 Hz is, which is what the files have.
fn loudness(sound: &[f32]) -> f32 {
    let (mut sine, mut cosine) = (0.0, 0.0);
    for (at, sample) in sound.iter().enumerate() {
        let turn = at as f32 / RATE as f32 * 440.0 * std::f32::consts::TAU;
        sine += (sample - VOICE) * turn.sin();
        cosine += (sample - VOICE) * turn.cos();
    }
    f32::hypot(sine, cosine) * 2.0 / sound.len() as f32
}

fn is_sound(sample: &f32) -> bool {
    (sample - VOICE).abs() > 0.01
}

/// Sound from where it starts on, and how many seconds of it there are.
fn heard(recorded: &[f32]) -> (&[f32], f32) {
    let from = recorded.iter().position(is_sound).unwrap_or(0);
    let to = recorded.iter().rposition(is_sound).unwrap_or(0);
    (&recorded[from..to], (to - from) as f32 / RATE as f32)
}

/// Whether the sound was over before the recording, so none of it is missing.
fn ends_inside(recorded: &[f32]) -> bool {
    let last_block = recorded.len().saturating_sub(FRAMES);
    (recorded.iter().rposition(is_sound)).is_some_and(|to| to < last_block)
}

#[test]
fn a_pressed_sound_is_recorded_on_top_of_the_voice() {
    // The files are half as loud on the right, and a microphone with one channel gets both sides.
    for (channels, expected) in [(1, 0.375), (2, 0.5)] {
        let mut host = Host::start(&format!("board-{channels}"));
        host.run(Some(1.0));
        let mut microphone = Microphone::start(&host, channels);
        microphone.wait_for_host();
        for name in ["tone.mp3", "tone.ogg", "tone.flac", "opus.ogg", "tone.m4a"] {
            // The first file that Windows decodes can take seconds to start on a slow PC, so a
            // sound that came too late to be heard whole is tried again, as after a long pause.
            let time = if name == "tone.m4a" { 4.0 } else { 1.0 };
            let mut recorded = Vec::new();
            for _ in 0..5 {
                host.press(name, &tone(name));
                recorded = microphone.record(time);
                let sound = String::from(name);
                assert_eq!(
                    host.next(),
                    Report::SoundStarted {
                        sound: sound.clone()
                    }
                );
                assert_eq!(host.next(), Report::SoundEnded { sound });
                if microphone.longest_pause < LONG_PAUSE && ends_inside(&recorded) {
                    break;
                }
            }
            let (sound, seconds) = heard(&recorded);
            let pause = microphone.longest_pause;
            assert!(
                (seconds - 0.5).abs() < 0.04,
                "{name}: {seconds} s, with a pause of {pause:?}"
            );
            let middle = &sound[4800..19_200];
            let level = loudness(middle);
            assert!((level - expected).abs() < 0.03, "{name}: {level}");
            let voice = middle.iter().sum::<f32>() / middle.len() as f32;
            assert!((voice - VOICE).abs() < 0.01, "the voice is gone: {voice}");
        }
        host.stop();
    }
}

#[test]
fn the_volume_and_both_ways_to_stop_work() {
    let mut host = Host::start("board-stop");
    host.run(Some(0.5));
    let mut microphone = Microphone::start(&host, 2);
    microphone.wait_for_host();
    for stops_all in [false, true] {
        host.press("a", &tone("tone.flac"));
        let recorded = microphone.record(0.2);
        let (sound, _) = heard(&recorded);
        let level = loudness(&sound[..4_800.min(sound.len())]);
        assert!((level - 0.25).abs() < 0.03, "{level} at half the volume");
        if stops_all {
            host.send(&Request::StopSounds);
        } else {
            host.press("a", &tone("tone.flac"));
        }
        microphone.record(0.1);
        let rest = microphone.record(0.3);
        assert!(rest.iter().all(|sample| (sample - VOICE).abs() < 1e-3));
        let sound = String::from("a");
        assert_eq!(
            host.next(),
            Report::SoundStarted {
                sound: sound.clone()
            }
        );
        assert_eq!(host.next(), Report::SoundEnded { sound });
    }

    host.run(None);
    microphone.record(0.2);
    host.press("a", &tone("tone.flac"));
    let recorded = microphone.record(0.3);
    assert!(recorded.iter().all(|sample| (sample - VOICE).abs() < 1e-3));
    host.run(Some(1.0));
    microphone.wait_for_host();
    host.press("a", &tone("tone.flac"));
    let recorded = microphone.record(0.3);
    assert!(heard(&recorded).1 > 0.1, "it comes back");
    host.stop();
}

#[test]
fn a_file_that_is_gone_says_so() {
    let mut host = Host::start("board-gone");
    host.run(Some(1.0));
    host.press("gone", Path::new("C:/nowhere/gone.mp3"));
    assert!(matches!(host.next(), Report::SoundStarted { .. }));
    let Report::SoundFailed { reason, .. } = host.next() else {
        panic!("it didn't fail");
    };
    assert!(reason.contains("isn't there"), "{reason}");
    assert!(matches!(host.next(), Report::SoundEnded { .. }));
    host.stop();
}
