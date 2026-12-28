//! What is going through the selected device right now: levels and spectrum, before and after.

use std::collections::VecDeque;
use std::f32::consts::PI;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::screen::Sight;
use devices::Listen;
use gpui::{prelude::*, *};
use link::{Live, Scope, TAP_FRAMES, Tap};
use realfft::{RealFftPlanner, RealToComplex, num_complex::Complex};

pub const COLUMNS: usize = 180;
pub const BARS: usize = 34;

const WINDOW: usize = 4096;
/// Meters that move thirty times a second look alive, and each time costs drawing the window.
/// Windows' timers usually tick every 15.6 ms, so this is just below two ticks.
const FRAME_TIME: Duration = Duration::from_millis(30);
const BAR_TIME: Duration = Duration::from_millis(45);
const TRY_AGAIN_AFTER: Duration = Duration::from_millis(500);
/// With nothing to draw, looking for sound this often is enough.
const IDLE_CHECK: Duration = Duration::from_millis(120);
const SILENT_AFTER: Duration = Duration::from_millis(250);
/// After this long without sound that was there before, the microphone gets opened again. Windows
/// ends all streams when it sleeps or a device goes away.
const STUCK_AFTER: Duration = Duration::from_secs(3);
/// How long no window may have been visible before the microphone is let go.
const HIDDEN_AFTER: Duration = Duration::from_secs(1);

const LOWEST_HZ: f32 = 20.0;
const OCTAVES: f32 = 9.965_784;
/// Voices and music fall off by about this much per octave, so leaning against it makes them
/// look level.
const TILT_DB_PER_OCTAVE: f32 = 3.0;
const SPECTRUM_FLOOR_DB: f32 = -92.0;
const SPECTRUM_TOP_DB: f32 = -8.0;
const METER_FLOOR_DB: f32 = -60.0;

const RISE_SECONDS: f32 = 0.025;
const FALL_SECONDS: f32 = 0.22;
const METER_FALL_PER_SECOND: f32 = 0.55;

/// Where a device's sound can be looked at.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub scope: Scope,
    pub device: String,
    /// The recording device to keep running, so there is something to see while no app records.
    pub listen_to: Option<String>,
}

/// One of the two places the sound is looked at. Everything in it goes from 0 to 1.
pub struct View {
    tap: Tap,
    samples: Vec<f32>,
    pub spectrum: [f32; COLUMNS],
    pub level: f32,
    pub bars: VecDeque<f32>,
    loudest: f32,
}

impl View {
    fn new(tap: Tap) -> View {
        View {
            tap,
            samples: vec![0.0; TAP_FRAMES],
            spectrum: [0.0; COLUMNS],
            level: 0.0,
            bars: VecDeque::from(vec![0.0; BARS]),
            loudest: 0.0,
        }
    }

    fn is_settled(&self) -> bool {
        const INVISIBLE: f32 = 0.002;
        self.level < INVISIBLE
            && self.spectrum.iter().all(|height| *height < INVISIBLE)
            && self.bars.iter().all(|bar| *bar < INVISIBLE)
    }
}

struct Analyzer {
    transform: Arc<dyn RealToComplex<f32>>,
    bell: Vec<f32>,
    input: Vec<f32>,
    output: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    power: Vec<f32>,
}

impl Analyzer {
    fn new() -> Analyzer {
        let transform = RealFftPlanner::new().plan_fft_forward(WINDOW);
        let turn = 2.0 * PI / WINDOW as f32;
        Analyzer {
            bell: (0..WINDOW)
                .map(|i| 0.5 - 0.5 * (turn * i as f32).cos())
                .collect(),
            input: transform.make_input_vec(),
            output: transform.make_output_vec(),
            scratch: transform.make_scratch_vec(),
            power: vec![0.0; WINDOW / 2 + 1],
            transform,
        }
    }

    /// The height of every column, from 0 to 1.
    fn columns(&mut self, samples: &[f32], sample_rate: f32) -> [f32; COLUMNS] {
        let newest = &samples[samples.len() - WINDOW..];
        for ((input, sample), weight) in self.input.iter_mut().zip(newest).zip(&self.bell) {
            *input = sample * weight;
        }
        (self.transform)
            .process_with_scratch(&mut self.input, &mut self.output, &mut self.scratch)
            .expect("the buffers were made by this very transform");
        // A full-scale sine reaches half of the window's sum, which is half of its length.
        let full_scale = (WINDOW as f32 / 4.0).powi(2);
        for (power, value) in self.power.iter_mut().zip(&self.output) {
            *power = value.norm_sqr() / full_scale;
        }
        let hz_per_bin = sample_rate / WINDOW as f32;
        let octaves_per_column = OCTAVES / (COLUMNS - 1) as f32;
        let half_column = 2f32.powf(octaves_per_column / 2.0);
        std::array::from_fn(|column| {
            let octave = octaves_per_column * column as f32;
            let hz = LOWEST_HZ * octave.exp2();
            let level =
                self.level_between(hz / half_column / hz_per_bin, hz * half_column / hz_per_bin);
            let tilted = level + TILT_DB_PER_OCTAVE * (hz / 1000.0).log2();
            let range = SPECTRUM_TOP_DB - SPECTRUM_FLOOR_DB;
            ((tilted - SPECTRUM_FLOOR_DB) / range).clamp(0.0, 1.0)
        })
    }

    /// The loudest bin in a range, or a value in between two bins when the range is that narrow.
    fn level_between(&self, from: f32, to: f32) -> f32 {
        let last = self.power.len() - 1;
        let (first, end) = (from.ceil() as usize, to.floor() as usize);
        if first < end {
            let bins = &self.power[first.min(last)..=end.min(last)];
            return decibels(bins.iter().copied().fold(0.0, f32::max));
        }
        let middle = (from + to) / 2.0;
        let below = (middle.floor() as usize).min(last - 1);
        let part = (middle - below as f32).clamp(0.0, 1.0);
        decibels(self.power[below]) * (1.0 - part) + decibels(self.power[below + 1]) * part
    }
}

fn decibels(power: f32) -> f32 {
    10.0 * power.max(1e-18).log10()
}

/// Whether Windows' audio engine runs the audio part of another version, which ignores our settings.
pub struct OtherVersionRuns(pub bool);

pub struct Monitor {
    source: Option<Source>,
    live: Option<Live>,
    listen: Option<Listen>,
    analyzer: Analyzer,
    pub before: View,
    pub after: View,
    position: u64,
    moved_at: Instant,
    drawn_at: Instant,
    bar_at: Instant,
    tried_at: Option<Instant>,
    listening_since: Instant,
    seen_at: Instant,
    other_version_runs: bool,
}

impl EventEmitter<OtherVersionRuns> for Monitor {}

impl Monitor {
    pub fn new() -> Monitor {
        let now = Instant::now();
        Monitor {
            source: None,
            live: None,
            listen: None,
            analyzer: Analyzer::new(),
            before: View::new(Tap::Before),
            after: View::new(Tap::After),
            position: 0,
            moved_at: now,
            drawn_at: now,
            bar_at: now,
            tried_at: None,
            listening_since: now,
            seen_at: now,
            other_version_runs: false,
        }
    }

    pub fn watch(&mut self, source: Option<Source>) {
        if self.source != source {
            self.source = source;
            self.live = None;
            self.listen = None;
            self.tried_at = None;
        }
    }

    /// Lets go of the device. A window that is still open takes it up again.
    pub fn stop(&mut self) {
        self.live = None;
        self.listen = None;
        self.tried_at = None;
    }

    /// Keeps everything moving until the window is gone. Call it once for each window.
    pub fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.keep_moving(Sight::new(), window, cx);
    }

    fn keep_moving(&mut self, mut sight: Sight, window: &mut Window, cx: &mut Context<Self>) {
        let is_still = self.before.is_settled() && self.after.is_settled();
        // A timer, because asking for the next frame wakes everything up at the full speed of the
        // screen.
        let wait = if is_still || !sight.can_see(window) {
            IDLE_CHECK
        } else {
            FRAME_TIME.saturating_sub(self.drawn_at.elapsed())
        };
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if sight.can_see(window) {
                    this.step(cx);
                } else if this.seen_at.elapsed() > HIDDEN_AFTER {
                    this.stop();
                }
                this.keep_moving(sight, window, cx);
            });
        })
        .detach();
    }

    fn step(&mut self, cx: &mut Context<Self>) {
        self.seen_at = Instant::now();
        self.connect(cx);
        let seconds = self.drawn_at.elapsed().as_secs_f32().min(0.2);
        self.drawn_at = Instant::now();
        let was_settled = self.before.is_settled() && self.after.is_settled();

        let (mut new_frames, mut sample_rate) = (0, 48_000.0);
        if let Some(live) = &self.live {
            let position = live.position();
            new_frames = position.wrapping_sub(self.position).min(TAP_FRAMES as u64) as usize;
            sample_rate = live.shape().sample_rate.max(8000) as f32;
            if new_frames > 0 {
                self.position = position;
                self.moved_at = Instant::now();
            }
        }
        let is_silent = self.moved_at.elapsed() > SILENT_AFTER;
        let starts_new_bar = self.bar_at.elapsed() >= BAR_TIME;
        if starts_new_bar {
            self.bar_at = Instant::now();
        }
        let rise = 1.0 - (-seconds / RISE_SECONDS).exp();
        let fall = 1.0 - (-seconds / FALL_SECONDS).exp();
        for view in [&mut self.before, &mut self.after] {
            let mut peak = 0.0f32;
            let mut target = [0.0; COLUMNS];
            if let Some(live) = self.live.as_ref().filter(|_| !is_silent) {
                let samples = &mut view.samples[..new_frames.max(WINDOW)];
                live.read_tap(view.tap, samples);
                let new = &samples[samples.len() - new_frames..];
                peak = new.iter().fold(0.0, |peak, sample| peak.max(sample.abs()));
                target = self.analyzer.columns(samples, sample_rate);
            }
            for (height, target) in view.spectrum.iter_mut().zip(target) {
                let speed = if target > *height { rise } else { fall };
                *height += (target - *height) * speed;
            }
            let level = meter_level(peak);
            view.level = level
                .max(view.level - METER_FALL_PER_SECOND * seconds)
                .max(0.0);
            view.loudest = view.loudest.max(level);
            if starts_new_bar {
                view.bars.pop_front();
                view.bars.push_back(std::mem::take(&mut view.loudest));
            }
        }
        if !(was_settled && self.before.is_settled() && self.after.is_settled()) {
            cx.notify();
        }
    }

    /// The memory only exists once a stream ran, so this keeps trying.
    fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else {
            return;
        };
        let is_too_early = self
            .tried_at
            .is_some_and(|at| at.elapsed() < TRY_AGAIN_AFTER);
        if is_too_early {
            return;
        }
        self.tried_at = Some(Instant::now());
        if self.live.is_none() {
            let key = link::device_key(&source.device);
            self.live = Live::open(source.scope, &key).ok();
            self.position = self.live.as_ref().map_or(0, Live::position);
            if source.scope == Scope::System {
                self.compare_versions(&key, cx);
            }
        }
        let did_stop =
            self.moved_at > self.listening_since && self.moved_at.elapsed() > STUCK_AFTER;
        if did_stop {
            self.listen = None;
        }
        if self.listen.is_none()
            && let Some(device) = source.listen_to
        {
            self.listen = Listen::start(device).ok();
            self.listening_since = Instant::now();
        }
    }

    /// Without any stream nobody can tell, so what was found last stays.
    fn compare_versions(&mut self, device_key: &str, cx: &mut Context<Self>) {
        let other_version_runs = self.live.is_none()
            && (self.other_version_runs || Live::is_other_version_there(Scope::System, device_key));
        if other_version_runs != self.other_version_runs {
            self.other_version_runs = other_version_runs;
            cx.emit(OtherVersionRuns(other_version_runs));
        }
    }
}

fn meter_level(peak: f32) -> f32 {
    let decibels = 20.0 * peak.max(1e-6).log10();
    (1.0 - decibels / METER_FLOOR_DB).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::{Analyzer, COLUMNS, LOWEST_HZ, OCTAVES, PI, TAP_FRAMES, meter_level};

    #[test]
    fn a_tone_shows_up_at_its_frequency() {
        let mut analyzer = Analyzer::new();
        for hz in [100.0f32, 1000.0, 8000.0] {
            let tone: Vec<f32> = (0..TAP_FRAMES)
                .map(|i| 0.5 * (2.0 * PI * hz * i as f32 / 48_000.0).sin())
                .collect();
            let columns = analyzer.columns(&tone, 48_000.0);
            let loudest = (0..COLUMNS)
                .max_by(|a, b| columns[*a].total_cmp(&columns[*b]))
                .expect("there are columns");
            let found = LOWEST_HZ * (OCTAVES * loudest as f32 / (COLUMNS - 1) as f32).exp2();
            assert!(
                (found / hz).log2().abs() < 0.12,
                "{hz} Hz showed at {found}"
            );
            assert!(columns[loudest] > 0.8);
        }
    }

    #[test]
    fn full_scale_fills_the_meter_and_silence_empties_it() {
        assert_eq!(meter_level(1.0), 1.0);
        assert_eq!(meter_level(0.0), 0.0);
        assert!((meter_level(0.031_62) - 0.5).abs() < 0.01);
    }
}
