use std::f32::consts::PI;

use crate::resample::dot;

/// Reads between samples, without letting through what the new speed has no room for.
pub struct Kernel {
    speed: f64,
    /// Samples read on each side.
    half: usize,
    /// One row of `2 * half` weights for each place between two samples.
    weights: Box<[f32]>,
}

impl Kernel {
    /// Samples on each side at the original speed.
    const HALF: usize = 12;
    const PLACES: usize = 256;
    /// Samples on each side at the highest speed, and one for rounding.
    pub const REACH: usize = 40;

    pub fn new() -> Kernel {
        let mut kernel = Kernel {
            speed: 0.0,
            half: 0,
            weights: vec![0.0; (Kernel::PLACES + 1) * 2 * Kernel::REACH].into_boxed_slice(),
        };
        kernel.set_speed(1.0);
        kernel
    }

    pub fn set_speed(&mut self, speed: f64) {
        if speed == self.speed {
            return;
        }
        self.speed = speed;
        let cutoff = speed.recip().min(1.0) as f32;
        self.half = ((Kernel::HALF as f32 / cutoff) as usize).min(Kernel::REACH - 1);
        for (place, row) in (self.weights.chunks_exact_mut(2 * self.half))
            .take(Kernel::PLACES + 1)
            .enumerate()
        {
            let part = place as f32 / Kernel::PLACES as f32;
            for (i, weight) in row.iter_mut().enumerate() {
                let x = (i as f32 + 1.0 - self.half as f32 - part).abs() * cutoff;
                *weight = cutoff * Kernel::shape(x);
            }
        }
    }

    fn shape(x: f32) -> f32 {
        if x >= Kernel::HALF as f32 {
            return 0.0;
        }
        let sinc = if x < 1e-4 {
            1.0
        } else {
            (PI * x).sin() / (PI * x)
        };
        sinc * (0.5 * PI * x / Kernel::HALF as f32).cos().powi(2)
    }

    /// The sound `offset` samples after `middle`.
    pub fn read(&self, sound: &[f32], middle: usize, offset: f64) -> f32 {
        let whole = offset.floor();
        let place = ((offset - whole) * Kernel::PLACES as f64).round() as usize;
        let width = 2 * self.half;
        let start = (middle as i64 + whole as i64 + 1 - self.half as i64) as usize;
        dot(
            &self.weights[place * width..(place + 1) * width],
            &sound[start..start + width],
        )
    }
}
