//! Real-time processing: nothing here allocates, locks or blocks once it has been created.

mod cleaner;
mod eq;
mod gate;
mod noise;
mod pitch;
mod processor;
mod ramp;
mod resample;
mod sound;
mod stretch;

pub use eq::Equalizer;
pub use pitch::PitchShifter;
pub use processor::Processor;
pub use ramp::Ramp;
pub use resample::Resampler;
pub use sound::Sound;
pub use stretch::Stretch;

pub const MAX_CHANNELS: usize = 8;
