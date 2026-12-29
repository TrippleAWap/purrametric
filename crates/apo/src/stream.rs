use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use dsp::{MAX_CHANNELS, Processor};
use link::{Live, LiveShape, PluginSend, Scope, SettingsFile, Tap};

/// -120 dB. The rest of a filter's or a plugin's fading sound below that is as good as silence.
const INAUDIBLE: f32 = 1e-6;
/// Long enough for the pause before a plugin's late echo.
const QUIET_SECONDS: usize = 2;
const BLOCKS_BETWEEN_TRIES: u32 = 100;

/// One stream of sound through a device, for as long as its format stays the same.
///
/// Only [`Stream::new`] allocates. Everything else runs on the audio thread and never waits.
pub struct Stream {
    shape: LiveShape,
    channels: usize,
    processor: Processor,
    /// The channels the processor works on when there are more than it can take.
    front: Box<[f32]>,

    settings: Option<SettingsFile>,
    settings_in_use: Option<u32>,
    wants_plugins: bool,
    /// Sound may come from the plugin host while the device brings none.
    has_soundboard: bool,

    place: Option<Place>,
    plugins: PluginSend,

    quiet_frames: usize,
}

impl Stream {
    pub fn new(device_key: &str, shape: LiveShape, max_frames: usize, scope: Scope) -> Stream {
        let max_frames = max_frames.max(1);
        let channels = shape.channels as usize;
        let front_channels = channels.min(MAX_CHANNELS);
        let ten_ms = (shape.sample_rate as usize / 100).clamp(1, max_frames);
        let front_len = if channels > MAX_CHANNELS {
            max_frames * MAX_CHANNELS
        } else {
            0
        };
        let settings = SettingsFile::open(device_key).ok();
        let sound = (settings.as_ref())
            .and_then(SettingsFile::read)
            .unwrap_or_default();
        Stream {
            shape,
            channels,
            processor: Processor::new(shape.sample_rate, front_channels, ten_ms, &sound),
            front: vec![0.0; front_len].into_boxed_slice(),
            settings,
            settings_in_use: None,
            wants_plugins: sound.plugins,
            has_soundboard: sound.soundboard,
            place: Place::find(scope, device_key),
            plugins: PluginSend::new(max_frames, f64::from(shape.sample_rate)),
            quiet_frames: 0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// How much later the sound comes out with the settings of this moment.
    pub fn delay(&self) -> Duration {
        let of_plugins = if self.wants_plugins {
            let place = self.place.as_ref();
            let own = place.map_or(0, |place| place.live.plugin_latency() as usize);
            self.plugins.delay_frames() + own
        } else {
            0
        };
        let frames = self.processor.latency_frames() + of_plugins;
        Duration::from_secs_f64(frames as f64 / f64::from(self.shape.sample_rate))
    }

    /// Works on interleaved sound, in place. False when nothing can be heard in it any more.
    pub fn process(&mut self, sound: &mut [f32]) -> bool {
        let frames = sound.len() / self.channels;
        let is_input_quiet = sound.iter().all(|sample| *sample == 0.0);
        let enough = QUIET_SECONDS * self.shape.sample_rate as usize;
        let started = Instant::now();
        self.follow_settings();
        if is_input_quiet && self.quiet_frames >= enough && !self.has_soundboard {
            return false;
        }

        let is_seen = (self.place.as_mut()).is_some_and(|place| place.is_ours(self.shape));
        let live = (self.place.as_ref())
            .filter(|_| is_seen)
            .map(|place| &place.live);
        if let Some(live) = live {
            live.write_tap(Tap::Before, sound, self.channels);
        }
        if self.front.is_empty() {
            self.processor.process(sound);
        } else {
            process_front(&mut self.processor, &mut self.front, sound, self.channels);
        }
        if let Some(live) = live {
            let channels = self.channels;
            (self.plugins).process(live, self.wants_plugins, sound, channels);
            live.write_tap(Tap::After, sound, channels);
            let available = frames as f64 / f64::from(self.shape.sample_rate);
            let load = started.elapsed().as_secs_f64() / available;
            live.advance(frames, load as f32);
        }

        let is_output_quiet = sound.iter().all(|sample| sample.abs() <= INAUDIBLE);
        self.quiet_frames = if is_input_quiet && is_output_quiet {
            self.quiet_frames + frames
        } else {
            0
        };
        !is_output_quiet
    }

    fn follow_settings(&mut self) {
        let Some(settings) = &self.settings else {
            return;
        };
        let newest = settings.sequence();
        if self.settings_in_use == Some(newest) {
            return;
        }
        if let Some(sound) = settings.read() {
            self.processor.set(&sound);
            self.wants_plugins = sound.plugins;
            self.has_soundboard = sound.soundboard;
            self.settings_in_use = Some(newest);
        }
    }
}

/// Leaves the channels after the first [`MAX_CHANNELS`] as they are.
fn process_front(processor: &mut Processor, front: &mut [f32], sound: &mut [f32], channels: usize) {
    for block in sound.chunks_mut(front.len() / MAX_CHANNELS * channels) {
        let front = &mut front[..block.len() / channels * MAX_CHANNELS];
        let (frames, _) = front.as_chunks_mut::<MAX_CHANNELS>();
        for (to, from) in frames.iter_mut().zip(block.chunks_exact(channels)) {
            to.copy_from_slice(&from[..MAX_CHANNELS]);
        }
        processor.process(front);
        let (frames, _) = front.as_chunks::<MAX_CHANNELS>();
        for (to, from) in block.chunks_exact_mut(channels).zip(frames) {
            to[..MAX_CHANNELS].copy_from_slice(from);
        }
    }
}

/// A stream's place in the shared memory of its device. When several run at once, as with a
/// microphone that is open for calls and for recording, only one has it, and with it the plugins.
struct Place {
    live: Live,
    number: u32,
    blocks_until_next_try: u32,
    position_at_last_try: Option<u64>,
}

impl Place {
    fn find(scope: Scope, device_key: &str) -> Option<Place> {
        static STREAMS: AtomicU32 = AtomicU32::new(0);
        Some(Place {
            live: Live::create(scope, device_key).ok()?,
            number: STREAMS.fetch_add(1, Ordering::Relaxed),
            blocks_until_next_try: 0,
            position_at_last_try: None,
        })
    }

    fn is_ours(&mut self, shape: LiveShape) -> bool {
        if self.live.is_claimed_by(self.number) {
            return true;
        }
        if self.blocks_until_next_try > 0 {
            self.blocks_until_next_try -= 1;
            return false;
        }
        self.blocks_until_next_try = BLOCKS_BETWEEN_TRIES;
        if self.live.claim(self.number, shape) {
            return true;
        }
        let position = self.live.position();
        let has_owner_stopped = self.position_at_last_try.replace(position) == Some(position);
        if has_owner_stopped {
            self.live.take_over(self.number, shape);
        }
        has_owner_stopped
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.live.release(self.number);
    }
}

#[cfg(test)]
mod tests {
    use link::PluginReceive;

    use super::*;

    const FRAMES: usize = 480;

    fn stream(device: &str, channels: u32) -> Stream {
        let shape = LiveShape {
            sample_rate: 48_000,
            channels,
        };
        Stream::new(device, shape, FRAMES, Scope::Session)
    }

    #[test]
    fn plugins_change_the_front_pair_and_nothing_else() {
        let device = format!("test-plugins-{}", std::process::id());
        let mut stream = stream(&device, 16);
        stream.wants_plugins = true;
        let mut sound = vec![0.5; FRAMES * 16];
        assert!(stream.process(&mut sound));

        let live = Live::open(Scope::Session, &device).unwrap();
        let mut host = PluginReceive::start(&live, 0);
        let (mut left, mut right) = ([0.0; FRAMES], [0.0; FRAMES]);
        for _ in 0..20 {
            sound.fill(0.5);
            stream.process(&mut sound);
            let count = host.take(&mut left, &mut right);
            left[..count].fill(0.1);
            right[..count].fill(0.2);
            host.answer(&left[..count], &right[..count]);
        }
        let mut expected = [0.5; 16];
        expected[..2].copy_from_slice(&[0.1, 0.2]);
        for frame in sound.as_chunks::<16>().0 {
            let is_right = (frame.iter().zip(&expected)).all(|(a, b)| (a - b).abs() < 1e-3);
            assert!(is_right, "{frame:?}");
        }
    }

    #[test]
    fn sounds_are_heard_through_a_muted_microphone() {
        let device = format!("test-muted-{}", std::process::id());
        let mut stream = stream(&device, 1);
        let mut sound = vec![0.0; FRAMES];
        for _ in 0..QUIET_SECONDS * 100 + 10 {
            assert!(!stream.process(&mut sound));
        }
        let live = Live::open(Scope::Session, &device).unwrap();
        let settings = SettingsFile::open_or_create(&device).unwrap();
        settings.write(&dsp::Sound::default().with_soundboard(true));
        stream.settings = Some(settings);

        let mut host = PluginReceive::start(&live, 0);
        let (mut left, mut right) = ([0.0; FRAMES], [0.0; FRAMES]);
        for number in 0..QUIET_SECONDS * 100 + 100 {
            sound.fill(0.0);
            let is_audible = stream.process(&mut sound);
            let count = host.take(&mut left, &mut right);
            // Quiet for longer than it takes to fall asleep, then a sound.
            let is_playing = number > QUIET_SECONDS * 100 + 50;
            left[..count].fill(if is_playing { 0.5 } else { 0.0 });
            host.answer(&left[..count], &right[..count]);
            if number > QUIET_SECONDS * 100 + 60 {
                assert!(is_audible && (sound[FRAMES - 1] - 0.5).abs() < 1e-3);
            }
        }
        std::fs::remove_file(SettingsFile::path(&device)).unwrap();
    }

    #[test]
    fn the_stream_that_runs_gets_the_place() {
        let device = format!("test-place-{}", std::process::id());
        let mut first = stream(&device, 2);
        let mut second = stream(&device, 2);
        let mut sound = vec![0.5; FRAMES * 2];
        let has_place = |stream: &Stream| {
            let place = stream.place.as_ref().unwrap();
            place.live.is_claimed_by(place.number)
        };
        for _ in 0..3 * BLOCKS_BETWEEN_TRIES {
            first.process(&mut sound);
            second.process(&mut sound);
        }
        assert!(has_place(&first) && !has_place(&second));
        for _ in 0..3 * BLOCKS_BETWEEN_TRIES {
            second.process(&mut sound);
        }
        assert!(has_place(&second), "the first one has stopped");
        drop(second);
        first.process(&mut sound);
        for _ in 0..BLOCKS_BETWEEN_TRIES + 1 {
            first.process(&mut sound);
        }
        assert!(has_place(&first));
    }
}
