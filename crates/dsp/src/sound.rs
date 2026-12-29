use chain::filter::MAX_BANDS;
use chain::{Band, Chain, NoiseMethod};

/// The part of a [`Chain`] the audio thread needs, in a fixed size so it can be copied there
/// without allocating.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sound {
    /// How much noise to remove, from 0 to 1. Off when `None`.
    pub noise: Option<f32>,
    pub method: NoiseMethod,
    pub gate: bool,
    /// Semitones higher. Off when `None`.
    pub pitch: Option<f32>,
    /// dB.
    pub preamp: f32,
    /// Whether the plugin host takes part, for plugins or for the soundboard.
    pub plugins: bool,
    /// Whether sounds may start at any time, even while the device itself is silent.
    pub soundboard: bool,
    bands: [Band; MAX_BANDS],
    band_count: usize,
}

impl Default for Sound {
    fn default() -> Self {
        Sound::new(None, false, 0.0, false, &[])
    }
}

impl Sound {
    pub fn new(
        noise: Option<f32>,
        gate: bool,
        preamp: f32,
        plugins: bool,
        bands: &[Band],
    ) -> Sound {
        let band_count = bands.len().min(MAX_BANDS);
        let mut kept = [Band::default(); MAX_BANDS];
        kept[..band_count].copy_from_slice(&bands[..band_count]);
        Sound {
            noise,
            method: NoiseMethod::default(),
            gate,
            pitch: None,
            preamp,
            plugins,
            soundboard: false,
            bands: kept,
            band_count,
        }
    }

    pub fn with_method(mut self, method: NoiseMethod) -> Sound {
        self.method = method;
        self
    }

    pub fn with_pitch(mut self, semitones: Option<f32>) -> Sound {
        self.pitch = semitones;
        self
    }

    pub fn with_soundboard(mut self, is_on: bool) -> Sound {
        self.plugins |= is_on;
        self.soundboard = is_on;
        self
    }

    pub fn of(chain: &Chain) -> Sound {
        if !chain.enabled {
            return Sound::default();
        }
        let is_eq_on = chain.eq.enabled;
        // The curve's highest point hardly depends on the sample rate, so the most common one does.
        let preamp = if is_eq_on {
            chain.eq.effective_preamp(48_000.0)
        } else {
            0.0
        };
        Sound::new(
            chain.noise.enabled.then_some(chain.noise.strength),
            chain.noise.gate,
            preamp,
            chain.plugins.iter().any(|plugin| plugin.enabled),
            if is_eq_on { &chain.eq.bands } else { &[] },
        )
        .with_method(chain.noise.method)
        .with_pitch(chain.pitch.shift())
        .with_soundboard(chain.soundboard.is_on())
    }

    pub fn bands(&self) -> &[Band] {
        &self.bands[..self.band_count]
    }
}
