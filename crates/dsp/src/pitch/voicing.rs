use realfft::num_complex::Complex32;

use super::fourier::Fourier;

const PITCH_HZ: (f64, f64) = (70.0, 1100.0);
/// How alike neighboring pulses have to be to count as voice.
const VOICED_FROM: f32 = 0.45;
/// Below this the slice is silence.
const QUIETEST_POWER: f32 = 1e-9;

/// Tells sounds with pulses, like a voice, from noise.
pub struct Voicing {
    rate: f64,
    spectrum: Box<[Complex32]>,
    alike: Box<[f32]>,
    /// How alike the window is to itself. It hides part of the likeness of far pulses.
    window_alike: Box<[f32]>,
    window_len: usize,
}

impl Voicing {
    pub fn new(rate: f64, fourier: &Fourier) -> Voicing {
        let column = || vec![0.0; fourier.len()].into_boxed_slice();
        Voicing {
            rate,
            spectrum: vec![Complex32::ZERO; fourier.bins()].into_boxed_slice(),
            alike: column(),
            window_alike: column(),
            window_len: 0,
        }
    }

    pub fn longest_period(rate: f64) -> f64 {
        rate / PITCH_HZ.0
    }

    /// Looks at the levels of a slice that was played at `speed`.
    pub fn is_voiced(
        &mut self,
        levels: &[f32],
        window: &[f32],
        speed: f64,
        fourier: &mut Fourier,
    ) -> bool {
        if self.window_len != window.len() {
            self.measure_window(window, fourier);
        }
        for (bin, level) in self.spectrum.iter_mut().zip(levels) {
            *bin = (level * level).into();
        }
        fourier.backward(&mut self.spectrum, &mut self.alike);
        let whole = self.alike[0];
        if whole < QUIETEST_POWER {
            return false;
        }
        let lags = |hz: f64| (self.rate / hz / speed) as usize;
        let longest = lags(PITCH_HZ.0).min(self.alike.len() / 2 - 2);
        let alike = |lag: usize| self.alike[lag] / whole / self.window_alike[lag].max(0.05);
        (lags(PITCH_HZ.1).max(2)..=longest).any(|lag| {
            let here = alike(lag);
            let is_peak = here > alike(lag - 1) && here >= alike(lag + 1);
            // Far pulses are measured on less sound, so they have to be a little more alike.
            is_peak && here - 0.1 * lag as f32 / longest as f32 > VOICED_FROM
        })
    }

    fn measure_window(&mut self, window: &[f32], fourier: &mut Fourier) {
        self.window_len = window.len();
        self.window_alike.fill(0.0);
        self.window_alike[..window.len()].copy_from_slice(window);
        fourier.forward(&mut self.window_alike, &mut self.spectrum);
        for bin in &mut self.spectrum {
            *bin = bin.norm_sqr().into();
        }
        fourier.backward(&mut self.spectrum, &mut self.window_alike);
        let whole = self.window_alike[0];
        self.window_alike.iter_mut().for_each(|x| *x /= whole);
    }
}
