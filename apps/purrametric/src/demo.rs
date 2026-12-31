//! Made-up devices, plugins and sound, for working on the window and for pictures of it that show
//! nothing of the PC they were taken on. Only in builds with the `demo` feature.
//!
//! `PURRAMETRIC_DEMO` lists what is different from an ordinary day, separated by commas:
//! - `new`: nothing is set up yet. `refuse` and `fail` say how setting up goes wrong.
//! - `none`: no devices. `crowded`: a lot of everything, with long names.
//! - `damaged`, `outdated`, `neighbour`, `trouble`: things that need a word.
//! - `popup`: opens the popup instead of the window, and keeps it open.
//! - `editor`: opens the editor of the first sound, as after adding it. `settings`: opens the
//!   settings. `lean`: hides the pitch and the plugins.
//! - `quiet`: doesn't take the focus. `watched`: keeps moving behind other windows. `silent`:
//!   nobody speaks.
//! - `cream`, `plum`: another theme. `125`, `150`, `200`: scaling in percent.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chain::message::FoundPlugin;
use chain::{
    AppAudio, AppSource, Band, Chain, DeviceSettings, FilterKind, Flow, Noise, Plugin,
    PluginFormat, Preset, Settings, Shown, SoundButton, Soundboard, Theme, presets,
};
use devices::{Cable, Device, Kind, RunningApp};
use dsp::Equalizer;
use gpui::Window;
use link::{Live, LiveShape, Scope, SettingsFile, Tap};
use setup::{Problem, State, Task};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SendMessageW, WM_DPICHANGED};

use crate::hosts::PluginState;
use crate::screen::Area;
use crate::studio::Hardware;
use crate::win;

const MICROPHONE: &str = "{0.0.1.00000000}.{de300000-0000-4000-8000-000000000001}";
const FULL_DPI: f32 = 96.0;

static PLUGIN_READY: PluginState = PluginState::Ready {
    latency_frames: 0,
    has_editor: true,
};
static PLUGIN_SLOW: PluginState = PluginState::Ready {
    latency_frames: 2048,
    has_editor: false,
};
static PLUGIN_LOADING: PluginState = PluginState::Loading;
static PLUGIN_FAILED: Mutex<Option<&'static PluginState>> = Mutex::new(None);
static IS_REPAIRED: AtomicBool = AtomicBool::new(false);
static SET_UP: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn has(what: &str) -> bool {
    std::env::var("PURRAMETRIC_DEMO")
        .is_ok_and(|scene| scene.split(',').any(|word| word.trim() == what))
}

pub fn plugin_state(plugin: &str) -> &'static PluginState {
    if !has("trouble") {
        return &PLUGIN_READY;
    }
    match plugin {
        "1" => PLUGIN_FAILED
            .lock()
            .expect("nothing panics while holding it")
            .get_or_insert_with(|| {
                Box::leak(Box::new(PluginState::Failed(
                    "The file is gone. It was in C:/VST3/Velvet Compressor.vst3.".into(),
                )))
            }),
        "2" => &PLUGIN_SLOW,
        _ => &PLUGIN_LOADING,
    }
}

/// A made-up sound for the waveform: a few words, then a long note.
pub fn peaks() -> sounds::Peaks {
    let levels = (0..420).map(|step| {
        let at = step as f32 / 100.0;
        let words = (at * 9.0).sin().abs() * (at * 2.3).cos().abs();
        let level = if at < 1.6 {
            words
        } else {
            0.8 * (-(at - 1.6) * 0.9).exp()
        };
        level * (0.85 + 0.15 * (step as f32 * 1.7).sin())
    });
    sounds::Peaks {
        levels: levels.collect(),
        step_seconds: 0.01,
        seconds: 4.2,
    }
}

/// One of them does, for pictures.
pub fn is_sound_playing(sound: &str) -> bool {
    sound == "sound 2" && !has("silent")
}

/// Keeps everything away from the settings of a real installation, and starts anew each time.
pub fn use_own_folders() {
    let folder = std::env::temp_dir().join("purrametric-demo");
    let _ = std::fs::remove_dir_all(&folder);
    for name in ["APPDATA", "ProgramData"] {
        // SAFETY: called first thing in `main`, while there is only one thread.
        unsafe { std::env::set_var(name, folder.join(name)) };
    }
}

/// Where a tray icon could be, for a popup without a click.
/// What the menu of apps offers.
pub fn running_apps() -> Vec<RunningApp> {
    let app = |exe: &str, name: &str, is_playing| RunningApp {
        exe: exe.into(),
        name: name.into(),
        is_playing,
    };
    vec![
        app("firefox.exe", "Firefox", true),
        app("spotify.exe", "Spotify", true),
        app("discord.exe", "Discord", false),
        app("notepad.exe", "Notepad", false),
        app("steam.exe", "Steam", false),
    ]
}

pub fn tray_icon() -> Area {
    Area {
        left: 1500.0,
        top: 1040.0,
        right: 1532.0,
        bottom: 1072.0,
    }
}

/// Makes a window believe it was moved to a screen with another scaling.
pub fn scale(window: &Window) {
    let Some(percent) = [125, 150, 200].into_iter().find(|it| has(&it.to_string())) else {
        return;
    };
    let Some(handle) = win::handle(window) else {
        return;
    };
    let handle = handle.0 as usize;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        let window = HWND(handle as *mut _);
        let factor = percent as f32 / 100.0;
        let mut area = RECT::default();
        // SAFETY: the handle is of a window of this process. A closed one only makes this fail.
        if unsafe { GetWindowRect(window, &mut area) }.is_err() {
            return;
        }
        let grown = |length: i32, most: i32| ((length as f32 * factor) as i32).min(most);
        let (width, height) = (
            grown(area.right - area.left, 1900),
            grown(area.bottom - area.top, 1040),
        );
        let area = RECT {
            left: 10,
            top: 10,
            right: 10 + width,
            bottom: 10 + height,
        };
        let dpi = (FULL_DPI * factor) as usize;
        // SAFETY: the message is handled before this returns, so the rectangle outlives its use.
        unsafe {
            SendMessageW(
                window,
                WM_DPICHANGED,
                Some(WPARAM(dpi << 16 | dpi)),
                Some(LPARAM(&raw const area as isize)),
            )
        };
    });
}

/// Takes the time a real setup would, and ends the way the scene says.
pub fn run_setup(task: &Task) -> Result<(), Problem> {
    std::thread::sleep(Duration::from_secs(3));
    if has("refuse") {
        return Err(Problem::Refused);
    }
    if has("fail") {
        return Err(Problem::Failed(
            "Windows' audio service didn't start again. Restarting the PC usually helps.".into(),
        ));
    }
    let mut set_up = SET_UP.lock().expect("nothing panics while holding it");
    match task {
        Task::Attach(devices) => set_up.extend(devices.iter().cloned()),
        Task::Detach(devices) => set_up.retain(|device| !devices.contains(device)),
        Task::Repair => IS_REPAIRED.store(true, Ordering::Relaxed),
        Task::RestartAudio => {}
        Task::Uninstall => set_up.clear(),
    }
    Ok(())
}

fn devices() -> Vec<Device> {
    let device = |number: u32, hardware: &str, what: &str, kind: Kind, flow: Flow| Device {
        id: MICROPHONE.replace("000001}", &format!("{number:06}}}")),
        name: format!("{what} ({hardware})"),
        hardware: hardware.into(),
        flow,
        kind,
        is_default: number == 1 || number == 3,
        container: hardware.into(),
    };
    use Flow::{Playback, Recording};
    if has("none") {
        return Vec::new();
    }
    let mut devices = vec![
        device(1, "Studio Mic", "Microphone", Kind::Microphone, Recording),
        device(2, "Webcam", "Microphone", Kind::Microphone, Recording),
        device(
            3,
            "Studio Headphones",
            "Headphones",
            Kind::Headphones,
            Playback,
        ),
        device(4, "USB DAC", "Speakers", Kind::Speakers, Playback),
        device(5, "Living Room TV", "Screen", Kind::Screen, Playback),
    ];
    if has("crowded") {
        devices[0].name =
            "Front Left Microphone Array (Extraordinarily Long Audio Interface Name 18i20)".into();
        devices.extend((6..22).map(|number| {
            let hardware = format!("Multichannel Interface Port {number}");
            let flow = if number % 2 == 0 { Recording } else { Playback };
            device(number, &hardware, "Line", Kind::Line, flow)
        }));
    }
    devices
}

pub fn hardware() -> Hardware {
    let devices = devices();
    let set_up = SET_UP.lock().expect("nothing panics while holding it");
    let state = |device: &Device| {
        let is_set_up = !has("new") && device.id == MICROPHONE || set_up.contains(&device.id);
        match is_set_up {
            true if has("damaged") && !IS_REPAIRED.load(Ordering::Relaxed) => State::Damaged,
            true => State::Attached,
            false => State::Detached,
        }
    };
    let attached = devices
        .iter()
        .map(|it| (it.id.clone(), state(it)))
        .collect();
    let cable = Cable {
        playback: "cable".into(),
        recording: "cable output".into(),
        microphone_name: "CABLE Output (VB-Audio Virtual Cable)".into(),
        other_playback: Vec::new(),
    };
    let neighbour = (MICROPHONE.to_owned(), "Equalizer APO");
    Hardware {
        attached,
        cables: if has("new") { Vec::new() } else { vec![cable] },
        neighbours: has("neighbour").then_some(neighbour).into_iter().collect(),
        devices,
    }
}

pub fn problems() -> Vec<&'static str> {
    if !has("trouble") {
        return Vec::new();
    }
    vec![
        "Warm Tape crashed, so it was turned off. The rest of the sound goes on.",
        "“Late night, version 3 (final).txt” was imported without: GraphicEQ, Convolution with \
         “impulse response of a very large room.wav”, and a filter of a kind Purrametric doesn't \
         know, on line 214 of the file",
    ]
}

pub fn save_presets() {
    for preset in own_presets() {
        let _ = chain::store::save_preset(&preset);
    }
}

fn own_presets() -> Vec<Preset> {
    let sound = |name: &str, bands: &[(FilterKind, f32, f32, f32)]| Preset {
        name: name.into(),
        eq: chain::Eq {
            bands: (bands.iter())
                .map(|(kind, freq, gain, q)| Band::new(*kind, *freq, *gain, *q))
                .collect(),
            ..chain::Eq::default()
        },
        noise: None,
        pitch: None,
    };
    use FilterKind::{Bell, HighShelf, LowShelf};
    let mut presets = vec![sound(
        "Evening radio",
        &[
            (LowShelf, 140.0, 4.0, 0.7),
            (Bell, 420.0, -3.0, 1.2),
            (HighShelf, 6000.0, -5.0, 0.7),
        ],
    )];
    if has("crowded") {
        presets.extend((1..40).map(|number| {
            let name = format!("My sound for recordings in the small room, take {number}");
            sound(&name, &[(Bell, 80.0 * number as f32, 6.0, 1.5)])
        }));
    }
    presets
}

pub fn settings() -> Settings {
    let mut settings = Settings {
        theme: match () {
            () if has("cream") => Theme::Cream,
            () if has("plum") => Theme::Plum,
            () => Theme::Charcoal,
        },
        check_for_updates: false,
        ..Settings::default()
    };
    if has("new") {
        return settings;
    }
    let plugin = |id: &str, name: &str, enabled: bool| Plugin {
        id: id.into(),
        name: name.into(),
        vendor: "Example Audio".into(),
        format: PluginFormat::Vst3,
        path: PathBuf::from(format!("C:/VST3/{name}.vst3")),
        class_id: String::new(),
        enabled,
    };
    let sound = |(number, name): (usize, &str)| SoundButton {
        // A few have their own keys, for pictures.
        shortcut: match number {
            1 => vec![0x11, 0x10, 0x31],
            2 => vec![0x11, 0x12, 0x41, 0x53],
            _ => Vec::new(),
        },
        volume: if number == 3 { 1.4 } else { 1.0 },
        speed: if number == 1 { 1.25 } else { 1.0 },
        start_seconds: if number == 1 { 0.62 } else { 0.0 },
        end_seconds: (number == 1).then_some(3.1),
        ..SoundButton::new(
            format!("sound {number}"),
            name.into(),
            PathBuf::from(format!("C:/Sounds/{name}.mp3")),
        )
    };
    let sounds = ["Air horn", "Applause", "Cat", "Drum roll", "Sad trombone"];
    let mut chain = Chain {
        enabled: true,
        noise: Noise {
            enabled: true,
            ..Noise::default()
        },
        eq: presets::built_in()[1].eq.clone(),
        plugins: vec![
            plugin("1", "Velvet Compressor", true),
            plugin("2", "Warm Tape", has("trouble")),
        ],
        soundboard: Soundboard {
            enabled: true,
            sounds: (1..).zip(sounds).map(sound).collect(),
            ..Soundboard::default()
        },
        app_audio: AppAudio {
            enabled: true,
            apps: vec![
                AppSource {
                    volume: 0.6,
                    ..AppSource::new("spotify.exe".into(), "Spotify".into())
                },
                AppSource::new("vlc.exe".into(), "VLC media player".into()),
            ],
        },
        ..Chain::default()
    };
    if has("crowded") {
        let name = "The whole intro of that one song everybody knows (extended version)";
        let more = (6..30).map(|number| sound((number, name)));
        chain.soundboard.sounds.extend(more);
        let name = "Vintage Broadcast Channel Strip with a Name That Goes On, Mk IV Deluxe";
        chain.plugins.push(plugin("3", name, true));
        chain.plugins.extend((4..12).map(|number| {
            plugin(
                &number.to_string(),
                &format!("Another Plugin {number}"),
                number % 3 > 0,
            )
        }));
        let more = (0..18).map(|number| {
            let freq = 30.0 * 1.4f32.powi(number);
            Band::new(FilterKind::Bell, freq, (number % 7 - 3) as f32 * 2.5, 2.0)
        });
        chain.eq.bands.extend(more);
    }
    if has("lean") {
        settings.shown = Shown {
            pitch: false,
            plugins: false,
            ..Shown::default()
        };
    }
    settings.selected = Some(MICROPHONE.into());
    let device = DeviceSettings {
        name: "Microphone (Studio Mic)".into(),
        flow: Flow::Recording,
        chain,
        preset: Some("Clear voice".into()),
    };
    settings.devices.insert(MICROPHONE.into(), device);
    settings
}

pub fn found_plugins() -> Vec<FoundPlugin> {
    if has("new") {
        return Vec::new();
    }
    let mut plugins = vec![
        ("Velvet Compressor".to_owned(), PluginFormat::Vst3),
        ("Warm Tape".to_owned(), PluginFormat::Vst3),
        ("Gentle De-Esser".to_owned(), PluginFormat::Vst3),
        ("Room Reverb".to_owned(), PluginFormat::Vst2),
        ("Silk Limiter".to_owned(), PluginFormat::Vst3),
        ("Tone Pitcher".to_owned(), PluginFormat::Vst2),
    ];
    if has("crowded") {
        plugins.extend((1..300).map(|number| {
            let name = format!("Studio Collection Parametric Something Number {number}");
            (name, PluginFormat::Vst3)
        }));
    }
    let found = |(name, format): (String, PluginFormat)| FoundPlugin {
        path: PathBuf::from(format!("C:/VST3/{name}.vst3")),
        name,
        vendor: "Example Audio".into(),
        format,
        class_id: String::new(),
    };
    plugins.into_iter().map(found).collect()
}

/// Does what the audio part does for a device, to somebody who speaks in a noisy room.
pub fn speak() {
    const RATE: u32 = 48_000;
    const BLOCK: usize = 480;
    if has("silent") {
        return;
    }
    std::thread::spawn(|| {
        let key = link::device_key(MICROPHONE);
        let Ok(live) = Live::create(Scope::Session, &key) else {
            return;
        };
        live.claim(
            1,
            LiveShape {
                sample_rate: RATE,
                channels: 1,
            },
        );
        let mut speaker = Speaker::new(RATE as f32);
        let mut eq = Equalizer::new(f64::from(RATE), 1);
        let (mut voice, mut noise) = ([0.0; BLOCK], [0.0; BLOCK]);
        let started = Instant::now();
        let mut block = 0;
        loop {
            block += 1;
            speaker.speak(&mut voice, &mut noise);
            let mut sound: [f32; BLOCK] = std::array::from_fn(|i| voice[i] + noise[i]);
            live.write_tap(Tap::Before, &sound, 1);
            let wanted = SettingsFile::open(&key).ok().and_then(|file| file.read());
            if let Some(wanted) = wanted {
                let noise_left = 1.0 - wanted.noise.unwrap_or(0.0);
                sound = std::array::from_fn(|i| voice[i] + noise[i] * noise_left.powi(2));
                eq.set(wanted.preamp, wanted.bands());
                eq.process(&mut sound);
            }
            live.write_tap(Tap::After, &sound, 1);
            live.advance(BLOCK, 0.012);
            let next = started + Duration::from_millis(10) * block;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
}

/// A buzz through the resonances of a mouth that changes its shape with every syllable.
struct Speaker {
    rate: f32,
    mouth: Equalizer,
    random: u32,
    turn: f32,
    pitch: f32,
    seconds_left: f32,
    loudness: f32,
    wanted_loudness: f32,
    rumble: f32,
}

impl Speaker {
    fn new(rate: f32) -> Speaker {
        Speaker {
            rate,
            mouth: Equalizer::new(f64::from(rate), 1),
            random: 7,
            turn: 0.0,
            pitch: 120.0,
            seconds_left: 0.0,
            loudness: 0.0,
            wanted_loudness: 0.0,
            rumble: 0.0,
        }
    }

    /// Evenly spread from 0 to 1.
    fn random(&mut self) -> f32 {
        self.random = self
            .random
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (self.random >> 8) as f32 / (1 << 24) as f32
    }

    fn start_syllable(&mut self) {
        let is_pause = self.random() < 0.3;
        self.seconds_left = 0.09 + 0.16 * self.random();
        self.wanted_loudness = if is_pause {
            0.0
        } else {
            0.2 + 0.8 * self.random()
        };
        self.pitch = 105.0 + 45.0 * self.random();
        let throat = 350.0 + 450.0 * self.random();
        let tongue = 1000.0 + 1300.0 * self.random();
        let resonance = |freq, gain| Band::new(FilterKind::Bell, freq, gain, 3.0);
        self.mouth.set(
            -29.0,
            &[
                Band::new(FilterKind::LowCut, 100.0, 0.0, 0.7),
                resonance(throat, 14.0),
                resonance(tongue, 15.0),
                resonance(2700.0, 14.0),
                Band::new(FilterKind::HighShelf, 4500.0, -10.0, 0.7),
            ],
        );
    }

    fn speak(&mut self, voice: &mut [f32], noise: &mut [f32]) {
        self.seconds_left -= voice.len() as f32 / self.rate;
        if self.seconds_left <= 0.0 {
            self.start_syllable();
        }
        let breath = 0.03 * self.loudness;
        for (voice, noise) in voice.iter_mut().zip(noise) {
            self.loudness += (self.wanted_loudness - self.loudness) * 0.0008;
            self.turn = (self.turn + self.pitch / self.rate).fract();
            let buzz = (1.0 - 2.0 * self.turn) * self.loudness;
            *voice = buzz + breath * (self.random() - 0.5);
            let hiss = self.random() - 0.5;
            self.rumble += (hiss - self.rumble) * 0.02;
            *noise = 0.006 * hiss + 0.05 * self.rumble;
        }
        self.mouth.process(voice);
    }
}
