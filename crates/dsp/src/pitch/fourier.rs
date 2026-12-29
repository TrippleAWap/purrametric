use std::sync::Arc;

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};

/// Turns slices into their spectrum and back, without allocating.
pub struct Fourier {
    forward: Arc<dyn RealToComplex<f32>>,
    backward: Arc<dyn ComplexToReal<f32>>,
    scratch: Box<[Complex32]>,
}

impl Fourier {
    pub fn new(len: usize) -> Fourier {
        let mut planner = RealFftPlanner::new();
        let forward = planner.plan_fft_forward(len);
        let backward = planner.plan_fft_inverse(len);
        let scratch_len = forward.get_scratch_len().max(backward.get_scratch_len());
        Fourier {
            forward,
            backward,
            scratch: vec![Complex32::ZERO; scratch_len].into_boxed_slice(),
        }
    }

    pub fn len(&self) -> usize {
        self.forward.len()
    }

    pub fn bins(&self) -> usize {
        self.len() / 2 + 1
    }

    /// Overwrites `sound` too.
    pub fn forward(&mut self, sound: &mut [f32], spectrum: &mut [Complex32]) {
        let scratch = &mut self.scratch[..self.forward.get_scratch_len()];
        (self.forward)
            .process_with_scratch(sound, spectrum, scratch)
            .expect("the lengths are those of the plan");
    }

    /// Overwrites `spectrum` too. The sound comes out [`Fourier::len`] times as loud.
    pub fn backward(&mut self, spectrum: &mut [Complex32], sound: &mut [f32]) {
        spectrum[0].im = 0.0;
        spectrum[spectrum.len() - 1].im = 0.0;
        let scratch = &mut self.scratch[..self.backward.get_scratch_len()];
        (self.backward)
            .process_with_scratch(spectrum, sound, scratch)
            .expect("the lengths are those of the plan");
    }
}
