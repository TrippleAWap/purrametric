//! What a device's processing chain is made of, how it is stored, and what its EQ curve looks like.

pub mod filter;
pub mod message;
mod model;
pub mod presets;
pub mod store;

pub use filter::{Band, FilterKind, MAX_BANDS, Section, Side, Slope};
pub use model::{
    AppAudio, AppSource, Chain, DeviceSettings, Eq, Flow, Noise, NoiseMethod, Pitch, Plugin,
    PluginFormat, Preset, Route, Settings, Shown, SoundButton, Soundboard, Theme,
};
