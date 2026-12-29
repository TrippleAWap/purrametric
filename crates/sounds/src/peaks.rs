//! How loud a file is along its length, for drawing it.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;

use crate::SoundFile;

/// Fine enough for a waveform as wide as a screen of a sound a few seconds long. An hour takes
/// 1.4 MB.
const STEP_SECONDS: f64 = 0.01;

#[derive(Clone, Debug, Default)]
pub struct Peaks {
    /// The loudest sample of each step, from 0 on.
    pub levels: Vec<f32>,
    pub step_seconds: f64,
    pub seconds: f64,
}

impl Peaks {
    /// Reads the whole file. `None` when `stop` was set.
    pub fn read(path: &Path, stop: &AtomicBool) -> Result<Option<Peaks>, String> {
        let mut file = SoundFile::open(path)?;
        let rate = f64::from(file.sample_rate());
        let step = ((rate * STEP_SECONDS).round() as usize).max(1);
        let mut peaks = Peaks {
            levels: Vec::new(),
            step_seconds: step as f64 / rate,
            seconds: 0.0,
        };
        let (mut frames, mut in_step, mut loudest, mut total) = (Vec::new(), 0, 0.0f32, 0u64);
        while file.read(&mut frames) {
            if stop.load(Relaxed) {
                return Ok(None);
            }
            total += frames.len() as u64;
            for [left, right] in &frames {
                loudest = loudest.max(left.abs()).max(right.abs());
                in_step += 1;
                if in_step == step {
                    peaks.levels.push(loudest);
                    (in_step, loudest) = (0, 0.0);
                }
            }
        }
        if total == 0 {
            return Err("There is no sound in this file, or it is damaged.".into());
        }
        if in_step > 0 {
            peaks.levels.push(loudest);
        }
        peaks.seconds = total as f64 / rate;
        Ok(Some(peaks))
    }

    /// The loudest level between two times.
    pub fn loudest(&self, from_seconds: f64, to_seconds: f64) -> f32 {
        let index = |seconds: f64| (seconds / self.step_seconds).max(0.0) as usize;
        let from = index(from_seconds).min(self.levels.len());
        let to = (index(to_seconds) + 1).clamp(from, self.levels.len());
        self.levels[from..to].iter().copied().fold(0.0, f32::max)
    }
}
