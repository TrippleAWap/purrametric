mod fourier;
mod kernel;
mod slices;
mod voicing;

use crate::Ramp;
use slices::Slices;

const FADE_SECONDS: f64 = 0.02;

/// Makes a sound higher or lower and keeps its speed. Costs nothing while it is off.
///
/// Only [`PitchShifter::new`] allocates.
pub struct PitchShifter {
    channels: usize,
    slices: Slices,
    /// The hop that is played while the next one is heard into its place.
    hop: Box<[f32]>,
    hop_frame: usize,
    /// 0 is the original sound, 1 the shifted one.
    mix: Ramp,
    is_on: bool,
    /// The first slice has to come out before there is anything but silence to hear.
    frames_until_mixed: usize,
}

impl PitchShifter {
    pub fn new(sample_rate: u32, channels: usize, semitones: Option<f32>) -> PitchShifter {
        let rate = f64::from(sample_rate);
        let slices = Slices::new(rate, channels);
        let mut shifter = PitchShifter {
            channels,
            hop: vec![0.0; slices.hop() * channels].into_boxed_slice(),
            slices,
            hop_frame: 0,
            mix: Ramp::new(
                if semitones.is_some() { 1.0 } else { 0.0 },
                rate,
                FADE_SECONDS,
            ),
            is_on: semitones.is_some(),
            frames_until_mixed: 0,
        };
        shifter.set(semitones);
        shifter
    }

    pub fn set(&mut self, semitones: Option<f32>) {
        let was_idle = self.is_idle();
        self.is_on = semitones.is_some();
        let Some(semitones) = semitones else {
            self.mix.set(0.0);
            return;
        };
        self.slices.set_speed((f64::from(semitones) / 12.0).exp2());
        self.mix.set(1.0);
        if was_idle {
            self.reset();
            self.frames_until_mixed = self.slices.latency();
        }
    }

    pub fn latency_frames(&self) -> usize {
        if self.is_on { self.slices.latency() } else { 0 }
    }

    pub fn reset(&mut self) {
        self.slices.silence();
        self.hop.fill(0.0);
        self.hop_frame = 0;
    }

    pub fn is_idle(&self) -> bool {
        !self.is_on && self.mix.is_at(0.0)
    }

    pub fn process(&mut self, interleaved: &mut [f32]) {
        for frame in interleaved.chunks_exact_mut(self.channels) {
            let mix = if self.frames_until_mixed > 0 {
                self.frames_until_mixed -= 1;
                0.0
            } else {
                self.mix.next_gain()
            };
            let start = self.hop_frame * self.channels;
            let held = &mut self.hop[start..start + self.channels];
            for (sample, held) in frame.iter_mut().zip(held) {
                let shifted = std::mem::replace(held, *sample);
                *sample += mix * (shifted - *sample);
            }
            self.hop_frame += 1;
            if self.hop_frame == self.slices.hop() {
                self.hop_frame = 0;
                self.slices.process(&mut self.hop);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use super::*;

    const RATE: u32 = 48_000;

    fn sine(frequency: f64, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (0.5 * (i as f64 * frequency / f64::from(RATE) * TAU).sin()) as f32)
            .collect()
    }

    /// How strong `frequency` is in the sound. Measured in short pieces, because
    /// the phase may drift.
    fn strength(sound: &[f32], frequency: f64) -> f64 {
        const PIECE: usize = 1200;
        let step = frequency / f64::from(RATE) * TAU;
        let in_piece = |piece: &[f32; PIECE]| {
            let (cos, sin) = (piece.iter().enumerate()).fold((0.0, 0.0), |(cos, sin), (i, s)| {
                let angle = i as f64 * step;
                (
                    cos + f64::from(*s) * angle.cos(),
                    sin + f64::from(*s) * angle.sin(),
                )
            });
            (cos * cos + sin * sin).sqrt() / PIECE as f64
        };
        let (pieces, _) = sound.as_chunks::<PIECE>();
        pieces.iter().map(in_piece).sum::<f64>() / pieces.len() as f64
    }

    #[test]
    fn an_octave_up_doubles_the_frequency() {
        let mut shifter = PitchShifter::new(RATE, 1, Some(12.0));
        let mut sound = sine(220.0, 48_000);
        shifter.process(&mut sound);
        let steady = &sound[4800..];
        let (octave, original) = (strength(steady, 440.0), strength(steady, 220.0));
        assert!(
            octave > 10.0 * original,
            "440 Hz {octave}, 220 Hz {original}"
        );
    }

    #[test]
    fn a_fifth_down_lowers_the_frequency() {
        let mut shifter = PitchShifter::new(RATE, 2, Some(-7.0));
        let mut sound: Vec<f32> = sine(660.0, 48_000).iter().flat_map(|s| [*s; 2]).collect();
        shifter.process(&mut sound);
        let left: Vec<f32> = sound[9600..].iter().step_by(2).copied().collect();
        let lower = 660.0 * 2f64.powf(-7.0 / 12.0);
        let (shifted, original) = (strength(&left, lower), strength(&left, 660.0));
        assert!(
            shifted > 10.0 * original,
            "{lower} Hz {shifted}, 660 Hz {original}"
        );
    }

    #[test]
    fn off_changes_nothing() {
        let mut shifter = PitchShifter::new(RATE, 1, None);
        let input = sine(220.0, 4800);
        let mut output = input.clone();
        shifter.process(&mut output);
        assert_eq!(output, input);
        assert_eq!(shifter.latency_frames(), 0);
    }

    #[test]
    fn switching_never_clicks() {
        let mut shifter = PitchShifter::new(RATE, 1, None);
        let mut output = sine(220.0, 96_000);
        for (i, block) in output.chunks_mut(480).enumerate() {
            if i % 20 == 0 {
                let semitones = [None, Some(5.0), Some(-3.0), None, Some(12.0)][i / 20 % 5];
                shifter.set(semitones);
            }
            shifter.process(block);
        }
        let biggest_step = output
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f32::max);
        assert!(biggest_step < 0.05, "stepped by {biggest_step}");
    }

    /// Glottal pulses through two resonances: an "ah" that repeats exactly.
    fn vowel(hz: f64, frames: usize) -> Vec<f32> {
        let period = f64::from(RATE) / hz;
        let resonances = [(700.0, 80.0), (1200.0, 100.0)];
        let mut memory = [[0.0f64; 2]; 2];
        let mut until_pulse = 0.0;
        let mut sound: Vec<f32> = (0..frames)
            .map(|_| {
                let is_pulse = until_pulse <= 0.0;
                until_pulse += if is_pulse { period - 1.0 } else { -1.0 };
                let mut sample = if is_pulse { -1.0 } else { 0.0 };
                for ((frequency, bandwidth), [one, two]) in resonances.into_iter().zip(&mut memory)
                {
                    let radius = (-0.5 * TAU * bandwidth / f64::from(RATE)).exp();
                    let turn = 2.0 * radius * (TAU * frequency / f64::from(RATE)).cos();
                    sample += turn * *one - radius * radius * *two;
                    (*one, *two) = (sample, *one);
                }
                sample as f32
            })
            .collect();
        let peak = sound.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
        sound.iter_mut().for_each(|x| *x *= 0.4 / peak);
        sound
    }

    fn rms(sound: &[f32]) -> f32 {
        (sound.iter().map(|x| x * x).sum::<f32>() / sound.len() as f32).sqrt()
    }

    /// Whatever doesn't repeat in a voice that repeated exactly is heard as grain.
    #[test]
    fn a_clean_voice_gets_no_grain() {
        for (semitones, period) in [(12.0, 192), (-12.0, 768)] {
            let mut sound = vowel(125.0, 96_000);
            PitchShifter::new(RATE, 1, Some(semitones)).process(&mut sound);
            let settled = &sound[48_000..];
            let grain: Vec<f32> = (settled.iter().zip(&settled[period..]))
                .map(|(now, later)| now - later)
                .collect();
            let share = rms(&grain) / rms(settled);
            assert!(share < 0.05, "{semitones} semitones: {share} is grain");
        }
    }

    #[test]
    fn sounds_stay_at_their_place_between_the_channels() {
        let (left, right) = (vowel(125.0, 48_000), sine(660.0, 48_000));
        let mut sound: Vec<f32> = (left.iter().zip(&right))
            .flat_map(|(voice, tone)| [voice + tone, 0.5 * voice - tone])
            .collect();
        let mut only_voice: Vec<f32> = left.iter().flat_map(|voice| [*voice, -voice]).collect();
        PitchShifter::new(RATE, 2, Some(4.0)).process(&mut only_voice);
        let (frames, _) = only_voice.as_chunks::<2>();
        assert!(
            frames
                .iter()
                .all(|[left, right]| (left + right).abs() < 1e-5)
        );
        assert!(
            rms(&only_voice[48_000..]) > 0.5 * rms(&left),
            "opposite channels cancelled out"
        );

        PitchShifter::new(RATE, 2, Some(4.0)).process(&mut sound);
        let (frames, _) = sound[48_000..].as_chunks::<2>();
        let tone_only: Vec<f32> = frames.iter().map(|[l, r]| l - 2.0 * r).collect();
        let voice_only: Vec<f32> = frames.iter().map(|[l, r]| l + r).collect();
        let higher = 660.0 * 2f64.powf(4.0 / 12.0);
        let (tone, leak) = (strength(&tone_only, higher), strength(&voice_only, higher));
        assert!(leak < 0.05 * tone, "the tone moved: {leak} of {tone}");
    }

    #[test]
    fn a_broken_sample_passes() {
        let mut shifter = PitchShifter::new(RATE, 1, Some(3.0));
        let mut sound = sine(220.0, 48_000);
        sound[9_600] = f32::NAN;
        sound[9_700] = f32::INFINITY;
        shifter.process(&mut sound);
        assert!(sound[24_000..].iter().all(|sample| sample.is_finite()));
        assert!(rms(&sound[24_000..]) > 0.2);
    }

    #[test]
    fn the_sound_comes_out_as_late_as_it_says() {
        let mut shifter = PitchShifter::new(RATE, 1, Some(0.01));
        let input = vowel(125.0, 48_000);
        let mut output = input.clone();
        shifter.process(&mut output);
        let likeness = |delay: usize| -> f32 {
            (output[delay..].iter().zip(&input))
                .map(|(a, b)| a * b)
                .sum()
        };
        let latency = shifter.latency_frames();
        let best =
            (latency - 190..latency + 190).max_by(|a, b| likeness(*a).total_cmp(&likeness(*b)));
        assert!(
            best.unwrap().abs_diff(latency) < 48,
            "{best:?} instead of {latency}"
        );
    }

    #[test]
    fn every_rate_and_channel_count_works() {
        for rate in [8_000, 16_000, 44_100, 96_000, 192_000] {
            for channels in [1, crate::MAX_CHANNELS] {
                for semitones in [-12.0, 12.0] {
                    let mut shifter = PitchShifter::new(rate, channels, Some(semitones));
                    let mut sound: Vec<f32> = (0..rate as usize / 2)
                        .map(|i| (0.3 * (i as f64 * 200.0 / f64::from(rate) * TAU).sin()) as f32)
                        .flat_map(|sample| std::iter::repeat_n(sample, channels))
                        .collect();
                    shifter.process(&mut sound);
                    let level = rms(&sound[sound.len() / 2..]);
                    assert!(
                        (0.17..0.25).contains(&level),
                        "{rate} Hz, {channels}: {level}"
                    );
                }
            }
        }
    }
}
