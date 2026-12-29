use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::filter::Band;

/// Whether a device plays or records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flow {
    Playback,
    Recording,
}

/// Everything done to a device's sound, in this order: noise suppression, pitch, EQ, plugins,
/// soundboard and other programs' sound, output.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Chain {
    pub enabled: bool,
    pub noise: Noise,
    pub pitch: Pitch,
    pub eq: Eq,
    pub plugins: Vec<Plugin>,
    pub soundboard: Soundboard,
    pub app_audio: AppAudio,
    pub route: Route,
}

impl Chain {
    /// What is left to do when the hidden parts are off.
    pub fn shown_only(&self, shown: &Shown) -> Chain {
        let mut chain = self.clone();
        chain.noise.enabled &= shown.noise;
        chain.pitch.enabled &= shown.pitch;
        chain.eq.enabled &= shown.eq;
        if !shown.plugins {
            chain
                .plugins
                .iter_mut()
                .for_each(|plugin| plugin.enabled = false);
        }
        chain.soundboard.enabled &= shown.soundboard;
        chain.app_audio.enabled &= shown.app_audio;
        chain
    }
}

/// How voices are told from noise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseMethod {
    /// DPDFNet: leaves voices whole, but needs more of the processor and delays the sound more.
    #[default]
    Clear,
    /// RNNoise.
    Light,
}

impl NoiseMethod {
    pub const ALL: [NoiseMethod; 2] = [NoiseMethod::Clear, NoiseMethod::Light];

    pub fn name(self) -> &'static str {
        match self {
            NoiseMethod::Clear => "Clear",
            NoiseMethod::Light => "Light",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Noise {
    pub enabled: bool,
    pub method: NoiseMethod,
    /// 0 keeps the sound as it is, 1 removes as much noise as it can.
    pub strength: f32,
    /// Also mutes whatever is left while nobody speaks.
    pub gate: bool,
}

impl Default for Noise {
    fn default() -> Self {
        Noise {
            enabled: false,
            method: NoiseMethod::default(),
            strength: 0.8,
            gate: false,
        }
    }
}

/// Makes a voice higher or lower without making it faster or slower.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pitch {
    pub enabled: bool,
    /// Higher when positive, from `-MAX_SEMITONES` to `MAX_SEMITONES`.
    pub semitones: f32,
}

impl Pitch {
    pub const MAX_SEMITONES: f32 = 12.0;

    /// The shift in semitones while it changes the sound, `None` while it doesn't.
    pub fn shift(&self) -> Option<f32> {
        (self.enabled && self.semitones != 0.0).then_some(self.semitones)
    }

    /// Within range, for values read from files somebody else may have written.
    pub fn sanitized(self) -> Pitch {
        let semitones = if self.semitones.is_finite() {
            self.semitones
                .clamp(-Pitch::MAX_SEMITONES, Pitch::MAX_SEMITONES)
        } else {
            0.0
        };
        Pitch { semitones, ..self }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Eq {
    pub enabled: bool,
    /// dB, applied before the bands. Ignored while `auto_preamp` is on.
    pub preamp: f32,
    /// Turns the sound down by the curve's highest boost, so boosts can't clip.
    pub auto_preamp: bool,
    pub bands: Vec<Band>,
}

impl Default for Eq {
    fn default() -> Self {
        Eq {
            enabled: true,
            preamp: 0.0,
            auto_preamp: true,
            bands: Vec::new(),
        }
    }
}

impl Eq {
    pub fn effective_preamp(&self, sample_rate: f64) -> f32 {
        if self.auto_preamp {
            -crate::filter::Response::new(&self.bands, sample_rate).peak_db() as f32
        } else {
            self.preamp
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginFormat {
    Vst3,
    Vst2,
}

impl PluginFormat {
    pub fn name(self) -> &'static str {
        match self {
            PluginFormat::Vst3 => "VST3",
            PluginFormat::Vst2 => "VST2",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Plugin {
    /// Tells two copies of one plugin apart, and names the file its settings are kept in.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub vendor: String,
    pub format: PluginFormat,
    pub path: PathBuf,
    /// Which plugin of the file it is, for VST3 files that hold several.
    #[serde(default)]
    pub class_id: String,
    pub enabled: bool,
}

/// Sounds to play into a microphone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Soundboard {
    pub enabled: bool,
    /// From 0 to 1, evenly spread for the ear. [`Soundboard::gain`] is what to multiply with.
    pub volume: f32,
    /// Also plays them on the default output.
    pub listen: bool,
    pub sounds: Vec<SoundButton>,
    /// Stops all sounds. See [`SoundButton::shortcut`].
    pub stop_shortcut: Vec<u16>,
}

impl Default for Soundboard {
    fn default() -> Self {
        Soundboard {
            enabled: false,
            volume: Soundboard::USUAL_VOLUME,
            listen: true,
            sounds: Vec::new(),
            stop_shortcut: Vec::new(),
        }
    }
}

impl Soundboard {
    /// Most sound files are much louder than a voice.
    pub const USUAL_VOLUME: f32 = 0.7;

    /// Whether there is anything to play.
    pub fn is_on(&self) -> bool {
        self.enabled && !self.sounds.is_empty()
    }

    pub fn gain(&self) -> f32 {
        if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0).powi(2)
        } else {
            0.0
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SoundButton {
    /// Tells two buttons with the same file apart.
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    /// From 0 to 2, evenly spread for the ear, where 1 leaves the file as it is.
    #[serde(default = "SoundButton::usual_volume")]
    pub volume: f32,
    #[serde(default)]
    pub start_seconds: f64,
    /// To the end of the file when `None`.
    #[serde(default)]
    pub end_seconds: Option<f64>,
    /// Windows' virtual-key codes of the keys that play it when they are held together, also
    /// while another program is in front. Empty for none.
    #[serde(default)]
    pub shortcut: Vec<u16>,
    /// How much faster than recorded it plays, from `MIN_SPEED` to `MAX_SPEED`. Faster also
    /// sounds higher.
    #[serde(default = "SoundButton::usual_speed")]
    pub speed: f32,
}

impl SoundButton {
    pub const MAX_VOLUME: f32 = 2.0;

    pub fn new(id: String, name: String, path: PathBuf) -> SoundButton {
        SoundButton {
            id,
            name,
            path,
            volume: SoundButton::usual_volume(),
            start_seconds: 0.0,
            end_seconds: None,
            shortcut: Vec::new(),
            speed: SoundButton::usual_speed(),
        }
    }

    fn usual_volume() -> f32 {
        1.0
    }

    fn usual_speed() -> f32 {
        1.0
    }

    pub const MIN_SPEED: f32 = 0.5;
    pub const MAX_SPEED: f32 = 2.0;

    /// Within range, for values read from files somebody else may have written.
    pub fn speed(&self) -> f32 {
        if self.speed.is_finite() {
            self.speed
                .clamp(SoundButton::MIN_SPEED, SoundButton::MAX_SPEED)
        } else {
            1.0
        }
    }

    /// How long the clip plays, when the file is this long.
    pub fn played_seconds(&self, file_seconds: f64) -> f64 {
        let end = self.end_seconds.unwrap_or(file_seconds).min(file_seconds);
        (end - self.start_seconds).max(0.0) / f64::from(self.speed())
    }

    pub fn gain(&self) -> f32 {
        if self.volume.is_finite() {
            self.volume.clamp(0.0, SoundButton::MAX_VOLUME).powi(2)
        } else {
            1.0
        }
    }

    pub fn is_trimmed(&self) -> bool {
        self.start_seconds > 0.0 || self.end_seconds.is_some()
    }
}

/// What other programs play, put into a microphone, as streaming apps do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppAudio {
    pub enabled: bool,
    pub apps: Vec<AppSource>,
}

impl AppAudio {
    /// The most programs that can be heard at once.
    pub const MOST: usize = 8;

    /// Whether there is anything to hear.
    pub fn is_on(&self) -> bool {
        self.enabled && !self.apps.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppSource {
    /// The name of its program file in lower case, such as `spotify.exe`. Every running copy of it
    /// is heard.
    pub exe: String,
    /// What people call it.
    pub name: String,
    /// From 0 to 2, evenly spread for the ear, where 1 leaves it as it is.
    #[serde(default = "AppSource::usual_volume")]
    pub volume: f32,
}

impl AppSource {
    pub const MAX_VOLUME: f32 = 2.0;

    pub fn new(exe: String, name: String) -> AppSource {
        AppSource {
            exe,
            name,
            volume: AppSource::usual_volume(),
        }
    }

    fn usual_volume() -> f32 {
        1.0
    }

    pub fn gain(&self) -> f32 {
        if self.volume.is_finite() {
            self.volume.clamp(0.0, AppSource::MAX_VOLUME).powi(2)
        } else {
            1.0
        }
    }
}

/// Where the processed sound goes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Route {
    /// Leaves the microphone as it is and sends the processed sound to a virtual one instead.
    pub to_virtual_mic: bool,
    /// The playback end of the virtual cable to send it to. The first one found when empty.
    pub cable: Option<String>,
}

/// A saved sound that can be put on any device.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub eq: Eq,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub noise: Option<Noise>,
    /// Left as it is on the device when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch: Option<Pitch>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceSettings {
    pub name: String,
    pub flow: Flow,
    #[serde(default)]
    pub chain: Chain,
    /// The preset the chain was last set to.
    #[serde(default)]
    pub preset: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Charcoal,
    Cream,
    Plum,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::Charcoal, Theme::Cream, Theme::Plum];

    pub fn name(self) -> &'static str {
        match self {
            Theme::Charcoal => "Charcoal",
            Theme::Cream => "Cream",
            Theme::Plum => "Plum",
        }
    }
}

/// What the app remembers between runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub check_for_updates: bool,
    pub show_sliders: bool,
    /// The id of the device the window last showed.
    pub selected: Option<String>,
    pub plugin_folders: Vec<PathBuf>,
    /// By device id.
    pub devices: BTreeMap<String, DeviceSettings>,
    pub shown: Shown,
}

/// Which parts of a device's rack are shown. A hidden one is off too, wherever it is turned on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shown {
    pub noise: bool,
    pub pitch: bool,
    pub eq: bool,
    pub plugins: bool,
    pub soundboard: bool,
    pub app_audio: bool,
}

impl Default for Shown {
    fn default() -> Self {
        Shown {
            noise: true,
            pitch: true,
            eq: true,
            plugins: true,
            soundboard: true,
            app_audio: true,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: Theme::default(),
            check_for_updates: true,
            show_sliders: false,
            selected: None,
            plugin_folders: Vec::new(),
            devices: BTreeMap::new(),
            shown: Shown::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_parts_are_off() {
        let mut chain = Chain::default();
        chain.noise.enabled = true;
        chain.pitch.enabled = true;
        chain.soundboard.enabled = true;
        chain.app_audio.enabled = true;
        chain.plugins.push(Plugin {
            id: "a".into(),
            name: "A".into(),
            vendor: String::new(),
            format: PluginFormat::Vst3,
            path: PathBuf::new(),
            class_id: String::new(),
            enabled: true,
        });
        let shown = Shown {
            noise: false,
            plugins: false,
            soundboard: false,
            ..Shown::default()
        };
        let left = chain.shown_only(&shown);
        assert!(!left.noise.enabled && !left.plugins[0].enabled && !left.soundboard.enabled);
        assert!(left.pitch.enabled && left.eq.enabled && left.app_audio.enabled);
        assert_eq!(chain.shown_only(&Shown::default()), chain);
    }

    #[test]
    fn settings_from_before_keep_everything_shown_and_at_usual_speed() {
        let sound = r#"{"id": "1", "name": "Boo", "path": "boo.wav"}"#;
        let sound: SoundButton = serde_json::from_str(sound).unwrap();
        assert_eq!(sound.speed(), 1.0);
        let settings: Settings = serde_json::from_str(r#"{"theme": "plum"}"#).unwrap();
        assert_eq!(settings.shown, Shown::default());
    }
}
