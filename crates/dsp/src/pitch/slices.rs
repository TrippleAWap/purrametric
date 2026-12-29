use std::collections::BinaryHeap;
use std::f32::consts::{PI, TAU};

use realfft::num_complex::Complex32;

use super::fourier::Fourier;
use super::kernel::Kernel;
use super::voicing::Voicing;

const HOP_SECONDS: f64 = 0.004;
/// How much of the sound goes into one slice.
const HEARD_SECONDS: f64 = 0.036;
/// The longest slice that comes out, at small changes of the pitch.
const LONGEST_SECONDS: f64 = 0.030;
const SHORTEST_SECONDS: f64 = 0.012;
/// Tones this much weaker than the strongest are left as they are.
const FAINTEST: f32 = 1e-5;
/// A slice this much louder than the one before has nothing to go on from, and starts unturned.
const NEW_SOUND: f32 = 0.05;
/// Share of the way back to the natural shape of the pulses that every slice takes. Without it the
/// tones drift apart, which smears the pulses more the further the pitch moves.
const PULL: f32 = 0.6;
const VOICED_EASE: f32 = 0.3;

/// Moves the pitch in short overlapping slices of the spectrum. Each slice is the sound played at
/// another speed. Its tones are then turned so that they go on from the slice before (phase
/// gradient heap integration, Průša and Holighaus 2017) and pulled back towards the shape the
/// pulses had (after the shape invariant phase vocoder, Röbel 2010).
///
/// All channels are turned alike, which keeps every sound at its place between them.
pub struct Slices {
    rate: f64,
    hop: usize,
    lookahead: usize,
    longest: usize,
    speed: f64,
    kernel: Kernel,
    fourier: Fourier,
    voicing: Voicing,
    voiced: f32,

    channels: Box<[Channel]>,
    slice: Box<[f32]>,
    spectrum: Box<[Complex32]>,
    window: Box<[f32]>,

    now: Tones,
    before: Tones,
    /// How far each tone went in the sound since the slice before.
    moved: Box<[f32]>,
    order: BinaryHeap<u64>,
    is_done: Box<[bool]>,

    /// Of all slices that reach each frame of the output.
    weight: Box<[f32]>,
    written: usize,
}

struct Channel {
    recent: Box<[f32]>,
    now: Box<[Complex32]>,
    before: Box<[Complex32]>,
    /// The output so far, as a ring.
    sum: Box<[f32]>,
}

/// The tones of one slice, one for each bin, in all channels together.
struct Tones {
    level: Box<[f32]>,
    /// How far the tone goes until the next slice, at the new pitch.
    advance: Box<[f32]>,
    /// How far it was turned from where it was in the sound.
    turn: Box<[f32]>,
}

impl Tones {
    fn new(bins: usize) -> Tones {
        let column = || vec![0.0; bins].into_boxed_slice();
        Tones {
            level: column(),
            advance: column(),
            turn: column(),
        }
    }

    fn silence(&mut self) {
        self.level.fill(0.0);
        self.advance.fill(0.0);
        self.turn.fill(0.0);
    }

    fn loudest(&self) -> f32 {
        self.level.iter().copied().fold(0.0, f32::max)
    }
}

impl Slices {
    pub fn new(rate: f64, channels: usize) -> Slices {
        let even = |seconds: f64| (seconds * rate / 2.0).round() as usize * 2;
        let longest = even(LONGEST_SECONDS);
        let fourier = Fourier::new(longest.next_power_of_two());
        let (len, bins) = (fourier.len(), fourier.bins());
        let lookahead = even(HEARD_SECONDS) / 2 + Kernel::REACH;
        let silence = |len: usize| vec![0.0; len].into_boxed_slice();
        let empty = || vec![Complex32::ZERO; bins].into_boxed_slice();
        Slices {
            rate,
            hop: (HOP_SECONDS * rate).round() as usize,
            lookahead,
            longest,
            speed: 1.0,
            kernel: Kernel::new(),
            voicing: Voicing::new(rate, &fourier),
            fourier,
            voiced: 0.0,
            channels: (0..channels)
                .map(|_| Channel {
                    recent: silence(2 * lookahead),
                    now: empty(),
                    before: empty(),
                    sum: silence(len),
                })
                .collect(),
            slice: silence(len),
            spectrum: empty(),
            window: silence(longest),
            now: Tones::new(bins),
            before: Tones::new(bins),
            moved: silence(bins),
            order: BinaryHeap::with_capacity(2 * bins),
            is_done: vec![false; bins].into_boxed_slice(),
            weight: silence(len),
            written: 0,
        }
    }

    pub fn hop(&self) -> usize {
        self.hop
    }

    pub fn latency(&self) -> usize {
        self.lookahead + self.longest / 2
    }

    /// Twice the speed is an octave higher.
    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed;
        self.kernel.set_speed(speed);
    }

    pub fn silence(&mut self) {
        for channel in &mut self.channels {
            channel.recent.fill(0.0);
            channel.now.fill(Complex32::ZERO);
            channel.before.fill(Complex32::ZERO);
            channel.sum.fill(0.0);
        }
        self.now.silence();
        self.before.silence();
        self.weight.fill(0.0);
        self.voiced = 0.0;
    }

    /// Takes in a hop of interleaved sound and replaces it with the next hop of the output.
    pub fn process(&mut self, hop: &mut [f32]) {
        self.listen(hop);
        let seconds = (HEARD_SECONDS / self.speed).clamp(SHORTEST_SECONDS, LONGEST_SECONDS);
        let len = ((seconds * self.rate / 2.0) as usize * 2).min(self.longest);
        self.cut(len);
        self.measure();
        self.connect();
        let is_voiced = self.voicing.is_voiced(
            &self.now.level,
            &self.window[..len],
            self.speed,
            &mut self.fourier,
        );
        self.voiced += VOICED_EASE * (f32::from(u8::from(is_voiced)) - self.voiced);
        self.straighten_pulses();
        self.add(len);
        self.take(hop);
        std::mem::swap(&mut self.now, &mut self.before);
        for channel in &mut self.channels {
            std::mem::swap(&mut channel.now, &mut channel.before);
        }
    }

    fn listen(&mut self, hop: &[f32]) {
        let count = self.channels.len();
        for (index, channel) in self.channels.iter_mut().enumerate() {
            channel.recent.copy_within(self.hop.., 0);
            let start = channel.recent.len() - self.hop;
            for (sample, frame) in (channel.recent[start..].iter_mut()).zip(hop.chunks_exact(count))
            {
                // One broken sample would otherwise stay in the tones for good.
                *sample = if frame[index].is_finite() {
                    frame[index]
                } else {
                    0.0
                };
            }
        }
    }

    /// Reads a slice of each channel at the new speed and takes its spectrum.
    fn cut(&mut self, len: usize) {
        let step = PI / len as f32;
        for (i, weight) in self.window[..len].iter_mut().enumerate() {
            *weight = (step * (i as f32 + 0.5)).sin().powi(2);
        }
        let half = len / 2;
        let start = self.slice.len() - half;
        for channel in &mut self.channels {
            let middle = channel.recent.len() - self.lookahead;
            self.slice.fill(0.0);
            for (i, weight) in self.window[..len].iter().enumerate() {
                let offset = (i as f64 - half as f64) * self.speed;
                let at = if i < half { start + i } else { i - half };
                self.slice[at] = weight * self.kernel.read(&channel.recent, middle, offset);
            }
            self.fourier.forward(&mut self.slice, &mut channel.now);
        }
    }

    /// Finds how loud each tone is, and how far it goes from slice to slice.
    fn measure(&mut self) {
        let speed = self.speed as f32;
        let bin_advance = TAU * self.hop as f32 / self.slice.len() as f32 / speed;
        for k in 0..self.now.level.len() {
            let (mut power, mut together) = (0.0, Complex32::ZERO);
            for channel in &self.channels {
                power += channel.now[k].norm_sqr();
                together += channel.now[k] * channel.before[k].conj();
            }
            self.now.level[k] = power.sqrt();
            self.moved[k] = together.arg();
            let expected = k as f32 * bin_advance;
            self.now.advance[k] = speed * (expected + wrap(self.moved[k] - expected));
        }
    }

    /// Lets every tone go on where the slice before left it, the strongest first. Weaker ones turn
    /// along with a stronger one next to them.
    fn connect(&mut self) {
        let (now, before) = (&mut self.now, &self.before);
        let bins = now.level.len();
        now.turn.fill(0.0);
        let (loudest_now, loudest_before) = (now.loudest(), before.loudest());
        if loudest_before < NEW_SOUND * loudest_now {
            return;
        }
        let faintest = FAINTEST * loudest_now.max(loudest_before);
        self.order.clear();
        let mut left = 0;
        for k in 0..bins {
            self.is_done[k] = now.level[k] <= faintest;
            if !self.is_done[k] {
                left += 1;
                self.order.push(entry(before.level[k], k, true));
            }
        }
        while left > 0
            && let Some(next) = self.order.pop()
        {
            let (k, is_before) = parts(next);
            if is_before {
                if !self.is_done[k] {
                    let advance = 0.5 * (now.advance[k] + before.advance[k]);
                    now.turn[k] = wrap(before.turn[k] + advance - self.moved[k]);
                    self.is_done[k] = true;
                    left -= 1;
                    self.order.push(entry(now.level[k], k, false));
                }
                continue;
            }
            let neighbors = [k.checked_sub(1), (k + 1 < bins).then_some(k + 1)];
            for other in neighbors.into_iter().flatten() {
                if !self.is_done[other] {
                    now.turn[other] = now.turn[k];
                    self.is_done[other] = true;
                    left -= 1;
                    self.order.push(entry(now.level[other], other, false));
                }
            }
        }
    }

    /// Finds the moment at which the sound itself fits the connected tones best, and moves them
    /// towards it.
    fn straighten_pulses(&mut self) {
        // Noise has no pulses, and would only be lined up with its own repetition.
        let pull = PULL * self.voiced;
        let shift = self.best_shift() / self.hop as f32;
        let now = &mut self.now;
        // A tone turned unevenly would change its loudness from slice to slice, which is heard as grain.
        let mut start = 0;
        while start < now.level.len() {
            let (peak, end) = tone_from(&now.level, start);
            let natural = wrap(now.advance[peak] * shift);
            let step = pull * wrap(natural - now.turn[peak]);
            for turn in &mut now.turn[start..end] {
                *turn = wrap(*turn + step);
            }
            start = end;
        }
    }

    /// In frames, by how much later the sound is most like the connected tones.
    fn best_shift(&mut self) -> f32 {
        for ((bin, level), turn) in (self.spectrum.iter_mut())
            .zip(&self.now.level)
            .zip(&self.now.turn)
        {
            *bin = Complex32::from_polar(*level, -turn);
        }
        self.fourier.backward(&mut self.spectrum, &mut self.slice);
        let len = self.slice.len() as i64;
        let fit = |lag: i64| self.slice[lag.rem_euclid(len) as usize];
        let reach = (Voicing::longest_period(self.rate) / self.speed / 2.0) as i64;
        let reach = reach.min(len / 2 - 1);
        let (mut best, mut shift) = (f32::MIN, 0);
        for lag in -reach..=reach {
            let far = lag.unsigned_abs() as f32 / reach as f32;
            let score = fit(lag) * (1.0 - 0.1 * far);
            if score > best {
                (best, shift) = (score, lag);
            }
        }
        shift as f32 + peak_offset([fit(shift - 1), fit(shift), fit(shift + 1)])
    }

    fn add(&mut self, len: usize) {
        for (bin, turn) in self.spectrum.iter_mut().zip(&self.now.turn) {
            *bin = Complex32::from_polar(1.0, *turn);
        }
        let size = self.slice.len();
        let half = len / 2;
        let first = self.written + self.longest / 2 + size - half;
        let scale = 1.0 / size as f32;
        for channel in &mut self.channels {
            // The heard phases stay in `now`, for the next slice to be compared with.
            let turned = &mut channel.before;
            for ((turned, heard), turn) in turned.iter_mut().zip(&channel.now).zip(&self.spectrum) {
                *turned = heard * turn;
            }
            self.fourier.backward(turned, &mut self.slice);
            for (i, weight) in self.window[..len].iter().enumerate() {
                let sample = self.slice[(size - half + i) % size];
                channel.sum[(first + i) % size] += sample * scale * weight;
            }
        }
        for (i, weight) in self.window[..len].iter().enumerate() {
            self.weight[(first + i) % size] += weight * weight;
        }
    }

    /// Takes what no later slice reaches.
    fn take(&mut self, hop: &mut [f32]) {
        const LEAST_WEIGHT: f32 = 1e-2;
        for frame in hop.chunks_exact_mut(self.channels.len()) {
            let weight = std::mem::take(&mut self.weight[self.written]).max(LEAST_WEIGHT);
            for (sample, channel) in frame.iter_mut().zip(&mut self.channels) {
                *sample = std::mem::take(&mut channel.sum[self.written]) / weight;
            }
            self.written = (self.written + 1) % self.weight.len();
        }
    }
}

/// Orders by level. Holds a tone and whether its level is that of the slice before.
fn entry(level: f32, bin: usize, is_before: bool) -> u64 {
    u64::from(level.to_bits()) << 32 | (bin as u64) << 1 | u64::from(is_before)
}

fn parts(entry: u64) -> (usize, bool) {
    ((entry as u32 >> 1) as usize, entry & 1 == 1)
}

/// The loudest bin of the tone that starts at `start`, and where the next tone starts.
fn tone_from(levels: &[f32], start: usize) -> (usize, usize) {
    let rises = |k: usize| k + 1 < levels.len() && levels[k + 1] > levels[k];
    let mut peak = start;
    while rises(peak) {
        peak += 1;
    }
    let mut end = peak + 1;
    while end < levels.len() && !rises(end) {
        end += 1;
    }
    (peak, end)
}

/// Where between its neighbors the top of a parabola through three points lies, from -0.5 to 0.5.
fn peak_offset([left, middle, right]: [f32; 3]) -> f32 {
    let bend = left - 2.0 * middle + right;
    if bend >= 0.0 {
        return 0.0;
    }
    (0.5 * (left - right) / bend).clamp(-0.5, 0.5)
}

fn wrap(angle: f32) -> f32 {
    angle - TAU * (angle / TAU).round_ties_even()
}
