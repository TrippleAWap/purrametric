use std::io;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64};

use crate::memory::{Event, Mapping, Shared};
use crate::settings_file;

/// How much recent sound can be looked at: 170 ms at 48 kHz.
pub const TAP_FRAMES: usize = 8192;
/// Plugins get the front pair. Any other channels go past them.
pub const HOST_CHANNELS: usize = 2;

const RING_FRAMES: usize = 8192;
const RING: usize = RING_FRAMES * HOST_CHANNELS;

/// Changes with the meaning of anything in [`Layout`]. After an update the audio engine may go on
/// with the old version for a while, and the two must not find each other then.
const VERSION: u32 = 1;
/// In the names of the memory. It goes up with the settings file's version too, because an audio
/// engine that can't read the settings has to be told apart from one that can.
const NAME_VERSION: u32 = VERSION + settings_file::VERSION;
/// How far to look for programs newer than this one.
const NEWER_VERSIONS: u32 = 16;

/// Positions wrap around at 2^64, which only lands in the same place of a ring this way.
const _: () = assert!(RING_FRAMES.is_power_of_two() && TAP_FRAMES.is_power_of_two());

/// Late answers in a row after which the plugin host counts as gone.
const PATIENCE: u32 = 50;
/// More would be heard as an echo of one's own voice, and wouldn't help a host that is too slow.
const MOST_BLOCKS_OF_DELAY: u64 = 3;

#[repr(C)]
struct Layout {
    /// Which processor uses this memory: its process in the high half, a number of its own in the
    /// low one. 0 when nobody does.
    owner: AtomicU64,
    /// Counts the times a stream started, possibly with another shape.
    epoch: AtomicU32,
    sample_rate: AtomicU32,
    channels: AtomicU32,
    /// The part of the available time the last block took, as the bits of an `f32`.
    load: AtomicU32,
    /// Frames that went through since the stream started.
    position: AtomicU64,

    host_is_here: AtomicU32,
    /// Frames of delay the plugins add themselves.
    host_latency: AtomicU32,
    /// Answers that came too late, so the sound went on without the plugins.
    late: AtomicU32,
    /// Processors that ever took part.
    arrivals: AtomicU32,
    /// Frames given to the plugin host, and frames it has finished.
    sent: AtomicU64,
    done: AtomicU64,

    before: [AtomicU32; TAP_FRAMES],
    after: [AtomicU32; TAP_FRAMES],
    to_host: [AtomicU32; RING],
    from_host: [AtomicU32; RING],
}

// SAFETY: only atomics, which are valid with any bits.
unsafe impl Shared for Layout {}

/// Who can find the memory of a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Everybody: made by the APO in the audio engine, which runs outside of the user's session.
    System,
    /// Processes in the same session: made by the engine when it feeds a virtual microphone.
    Session,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveShape {
    pub sample_rate: u32,
    pub channels: u32,
}

/// Where in the chain to look at the sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tap {
    Before,
    After,
}

/// The sound going through a device right now.
pub struct Live {
    memory: Mapping<Layout>,
    /// Set for each block the plugin host has to work on.
    wake: Event,
}

impl Live {
    /// For processors.
    pub fn create(scope: Scope, device_key: &str) -> io::Result<Live> {
        let memory: Mapping<Layout> = Mapping::create(&name(scope, device_key, "live"))?;
        memory.arrivals.fetch_add(1, Relaxed);
        Ok(Live {
            memory,
            wake: Event::named(&name(scope, device_key, "wake"))?,
        })
    }

    /// Fails while no stream has been there yet.
    pub fn open(scope: Scope, device_key: &str) -> io::Result<Live> {
        Ok(Live {
            memory: Mapping::open(&name(scope, device_key, "live"))?,
            wake: Event::named(&name(scope, device_key, "wake"))?,
        })
    }

    /// Whether a processor of an older or newer Purrametric, which doesn't follow our settings, has
    /// a stream of this device.
    pub fn is_other_version_there(scope: Scope, device_key: &str) -> bool {
        (1..=NAME_VERSION + NEWER_VERSIONS)
            .filter(|version| *version != NAME_VERSION)
            .any(|version| Mapping::<Layout>::exists(&name_in(version, scope, device_key, "live")))
    }

    /// Takes the memory for a processor. False when another one of this process has it; one left
    /// by a process that is gone is taken over.
    pub fn claim(&self, number: u32, shape: LiveShape) -> bool {
        let is_free = |owner: u64| owner == 0 || owner >> 32 != u64::from(std::process::id());
        self.occupy(number, shape, is_free)
    }

    /// Takes the memory even from another processor of this process, which has stopped without
    /// giving it back.
    pub fn take_over(&self, number: u32, shape: LiveShape) {
        self.occupy(number, shape, |_| true);
    }

    fn occupy(&self, number: u32, shape: LiveShape, may_take: impl Fn(u64) -> bool) -> bool {
        let mine = owner_id(number);
        let taken = (self.memory.owner).try_update(AcqRel, Acquire, |owner| {
            (may_take(owner) || owner == mine).then_some(mine)
        });
        if taken.is_err() {
            return false;
        }
        self.memory.sample_rate.store(shape.sample_rate, Relaxed);
        self.memory.channels.store(shape.channels, Relaxed);
        self.memory.host_is_here.store(0, Relaxed);
        self.memory.epoch.fetch_add(1, Release);
        self.wake.set();
        true
    }

    pub fn is_claimed_by(&self, number: u32) -> bool {
        self.memory.owner.load(Acquire) == owner_id(number)
    }

    pub fn release(&self, number: u32) {
        let _ = (self.memory.owner).compare_exchange(owner_id(number), 0, AcqRel, Relaxed);
    }

    pub fn is_in_use(&self) -> bool {
        self.memory.owner.load(Acquire) != 0
    }

    /// Goes up with each processor, for as long as anybody holds on to the memory.
    pub fn arrivals(&self) -> u32 {
        self.memory.arrivals.load(Relaxed)
    }

    pub fn epoch(&self) -> u32 {
        self.memory.epoch.load(Acquire)
    }

    pub fn shape(&self) -> LiveShape {
        LiveShape {
            sample_rate: self.memory.sample_rate.load(Relaxed),
            channels: self.memory.channels.load(Relaxed),
        }
    }

    pub fn position(&self) -> u64 {
        self.memory.position.load(Acquire)
    }

    pub fn load(&self) -> f32 {
        f32::from_bits(self.memory.load.load(Relaxed))
    }

    pub fn late_answers(&self) -> u32 {
        self.memory.late.load(Relaxed)
    }

    pub fn plugin_latency(&self) -> u32 {
        self.memory.host_latency.load(Relaxed)
    }

    pub fn wake(&self) -> &Event {
        &self.wake
    }

    /// Keeps a mono mix of the block that starts at the current position.
    pub fn write_tap(&self, tap: Tap, interleaved: &[f32], channels: usize) {
        let ring = self.tap(tap);
        let start = self.memory.position.load(Relaxed) as usize;
        let scale = 1.0 / channels as f32;
        for (i, frame) in interleaved.chunks_exact(channels).enumerate() {
            let mono = frame.iter().sum::<f32>() * scale;
            ring[(start + i) % TAP_FRAMES].store(mono.to_bits(), Relaxed);
        }
    }

    /// Ends a block: what was written to the taps can now be read.
    pub fn advance(&self, frames: usize, load: f32) {
        self.memory.load.store(load.to_bits(), Relaxed);
        self.memory.position.fetch_add(frames as u64, Release);
    }

    /// Copies the newest sound into `out`, at most [`TAP_FRAMES`] of it.
    pub fn read_tap(&self, tap: Tap, out: &mut [f32]) {
        let ring = self.tap(tap);
        let count = out.len().min(TAP_FRAMES);
        let end = self.position() as usize;
        for (i, sample) in out[..count].iter_mut().enumerate() {
            let at = end.wrapping_sub(count).wrapping_add(i) % TAP_FRAMES;
            let value = f32::from_bits(ring[at].load(Relaxed));
            *sample = if value.is_finite() { value } else { 0.0 };
        }
    }

    fn tap(&self, tap: Tap) -> &[AtomicU32; TAP_FRAMES] {
        match tap {
            Tap::Before => &self.memory.before,
            Tap::After => &self.memory.after,
        }
    }
}

fn owner_id(number: u32) -> u64 {
    u64::from(std::process::id()) << 32 | u64::from(number)
}

fn name(scope: Scope, device_key: &str, what: &str) -> String {
    name_in(NAME_VERSION, scope, device_key, what)
}

fn name_in(version: u32, scope: Scope, device_key: &str, what: &str) -> String {
    let space = match scope {
        Scope::System => "Global",
        Scope::Session => "Local",
    };
    format!("{space}\\Purrametric-{device_key}-{what}{version}")
}

/// The audio engine's side of the exchange with the plugin host. It never waits: every block
/// gets the answer to the one before, and if that isn't there yet, the sound goes on without the
/// plugins.
pub struct PluginSend {
    longest_block: u64,
    /// How far answers lag behind. One block to begin with. Some devices, virtual ones above all,
    /// fetch two blocks at once now and then, which leaves no time to answer the second: then it
    /// grows.
    delay: u64,
    /// The first frame this host got. Nothing before it has an answer.
    began: Option<u64>,
    missed: u32,
    came_from: Source,
    last: [f32; HOST_CHANNELS],
    /// What is left of the step between two sources, fading out so it isn't heard as a click.
    step: [f32; HOST_CHANNELS],
    step_decay: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Straight,
    Late,
    Plugins,
}

impl PluginSend {
    pub fn new(max_frames: usize, sample_rate: f64) -> PluginSend {
        const FADE_SECONDS: f64 = 0.004;
        let longest_block = max_frames.min(RING_FRAMES / 4) as u64;
        PluginSend {
            longest_block,
            delay: longest_block,
            began: None,
            missed: 0,
            came_from: Source::Straight,
            last: [0.0; HOST_CHANNELS],
            step: [0.0; HOST_CHANNELS],
            step_decay: (-1.0 / (FADE_SECONDS * sample_rate)).exp() as f32,
        }
    }

    /// How much later the sound comes out, not counting what the plugins hold back.
    pub fn delay_frames(&self) -> usize {
        self.delay as usize
    }

    /// Runs a block through the plugins, in place. Without a host it stays as it is.
    pub fn process(&mut self, live: &Live, wanted: bool, interleaved: &mut [f32], channels: usize) {
        let memory = &*live.memory;
        let used = channels.min(HOST_CHANNELS);
        let frames = (interleaved.len() / channels) as u64;
        let has_host = wanted && memory.host_is_here.load(Acquire) == 1;
        if !has_host || frames > self.longest_block {
            self.began = None;
            self.delay = self.longest_block;
            self.missed = 0;
            self.finish(Source::Straight, interleaved, channels);
            return;
        }

        let sent = memory.sent.load(Relaxed);
        let began = *self.began.get_or_insert(sent);
        for (i, frame) in interleaved.chunks_exact(channels).enumerate() {
            let at = (sent as usize + i) % RING_FRAMES * HOST_CHANNELS;
            memory.to_host[at].store(frame[0].to_bits(), Relaxed);
            memory.to_host[at + 1].store(frame[used - 1].to_bits(), Relaxed);
        }
        let sent = sent + frames;
        memory.sent.store(sent, Release);
        live.wake.set();

        let done = memory.done.load(Acquire);
        let mut start = sent.wrapping_sub(frames + self.delay);
        let is_answered = |start: u64| done.wrapping_sub(start.wrapping_add(frames)) as i64 >= 0;
        let most_delay = (MOST_BLOCKS_OF_DELAY * self.longest_block).min(RING_FRAMES as u64 / 2);
        while !is_answered(start) && self.delay + self.longest_block <= most_delay {
            self.delay += self.longest_block;
            start = start.wrapping_sub(self.longest_block);
        }
        if (start.wrapping_sub(began) as i64) < 0 {
            self.finish(Source::Straight, interleaved, channels);
            return;
        }
        let (ring, source) = if is_answered(start) {
            self.missed = 0;
            (&memory.from_host, Source::Plugins)
        } else {
            self.missed += 1;
            memory.late.fetch_add(1, Relaxed);
            if self.missed > PATIENCE {
                memory.host_is_here.store(0, Relaxed);
            }
            (&memory.to_host, Source::Late)
        };
        for (i, frame) in interleaved.chunks_exact_mut(channels).enumerate() {
            let at = (start as usize).wrapping_add(i) % RING_FRAMES * HOST_CHANNELS;
            for (channel, sample) in frame[..used].iter_mut().enumerate() {
                let value = f32::from_bits(ring[at + channel].load(Relaxed));
                *sample = if value.is_finite() { value } else { 0.0 };
            }
        }
        self.finish(source, interleaved, channels);
    }

    fn finish(&mut self, source: Source, interleaved: &mut [f32], channels: usize) {
        let used = channels.min(HOST_CHANNELS);
        if source != self.came_from {
            self.came_from = source;
            for (channel, step) in self.step[..used].iter_mut().enumerate() {
                *step = self.last[channel] - interleaved.get(channel).copied().unwrap_or(0.0);
            }
        }
        if self.step.iter().any(|step| step.abs() > 1e-6) {
            for frame in interleaved.chunks_exact_mut(channels) {
                for (sample, step) in frame[..used].iter_mut().zip(&mut self.step) {
                    *sample += *step;
                    *step *= self.step_decay;
                }
            }
        }
        if let Some(frame) = interleaved.chunks_exact(channels).last() {
            self.last[..used].copy_from_slice(&frame[..used]);
        }
    }
}

/// The plugin host's side of the exchange.
pub struct PluginReceive<'a> {
    live: &'a Live,
    position: u64,
}

impl<'a> PluginReceive<'a> {
    /// Announces the host. From now on it has to answer.
    pub fn start(live: &'a Live, latency: u32) -> PluginReceive<'a> {
        let memory = &*live.memory;
        let position = memory.sent.load(Acquire);
        // What the host before this one left unanswered goes back as it came.
        let unanswered = position.wrapping_sub(memory.done.load(Relaxed));
        for back in 1..=unanswered.min(RING_FRAMES as u64 / 2) {
            let at = position.wrapping_sub(back) as usize % RING_FRAMES * HOST_CHANNELS;
            for channel in 0..HOST_CHANNELS {
                let sample = memory.to_host[at + channel].load(Relaxed);
                memory.from_host[at + channel].store(sample, Relaxed);
            }
        }
        memory.done.store(position, Release);
        memory.late.store(0, Relaxed);
        memory.host_latency.store(latency, Relaxed);
        memory.host_is_here.store(1, Release);
        PluginReceive { live, position }
    }

    /// False once the audio engine gave up on this host or the stream started anew.
    pub fn is_wanted(&self) -> bool {
        self.live.memory.host_is_here.load(Acquire) == 1
    }

    pub fn set_latency(&self, latency: u32) {
        self.live.memory.host_latency.store(latency, Relaxed);
    }

    /// Takes the next frames, as many as are there and fit into `left` and `right`.
    pub fn take(&mut self, left: &mut [f32], right: &mut [f32]) -> usize {
        let memory = &*self.live.memory;
        let sent = memory.sent.load(Acquire);
        if sent.wrapping_sub(self.position) > (RING_FRAMES / 2) as u64 {
            // Too far behind for anybody to want the answers; start over with the newest.
            self.position = sent;
            memory.done.store(sent, Release);
        }
        let waiting = sent.wrapping_sub(self.position) as usize;
        let count = waiting.min(left.len()).min(right.len());
        for i in 0..count {
            let at = (self.position as usize).wrapping_add(i) % RING_FRAMES * HOST_CHANNELS;
            left[i] = f32::from_bits(memory.to_host[at].load(Relaxed));
            right[i] = f32::from_bits(memory.to_host[at + 1].load(Relaxed));
        }
        count
    }

    /// Gives back the frames of the last [`PluginReceive::take`].
    pub fn answer(&mut self, left: &[f32], right: &[f32]) {
        let memory = &*self.live.memory;
        for (i, (l, r)) in left.iter().zip(right).enumerate() {
            let at = (self.position as usize).wrapping_add(i) % RING_FRAMES * HOST_CHANNELS;
            memory.from_host[at].store(l.to_bits(), Relaxed);
            memory.from_host[at + 1].store(r.to_bits(), Relaxed);
        }
        self.position += left.len().min(right.len()) as u64;
        memory.done.store(self.position, Release);
    }
}

impl Drop for PluginReceive<'_> {
    fn drop(&mut self) {
        self.live.memory.host_is_here.store(0, Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAMES: usize = 480;

    fn live(test: &str) -> Live {
        let key = format!("test-{}-{test}", std::process::id());
        let live = Live::create(Scope::Session, &key).unwrap();
        let shape = LiveShape {
            sample_rate: 48_000,
            channels: 2,
        };
        assert!(live.claim(1, shape));
        live
    }

    fn block(number: usize) -> Vec<f32> {
        (0..FRAMES * 2)
            .map(|i| ((number * FRAMES * 2 + i) % 1000) as f32 / 1000.0)
            .collect()
    }

    fn answer_all(host: &mut PluginReceive, gain: f32) {
        let (mut left, mut right) = ([0.0; 1024], [0.0; 1024]);
        loop {
            let count = host.take(&mut left, &mut right);
            if count == 0 {
                return;
            }
            for sample in left[..count].iter_mut().chain(&mut right[..count]) {
                *sample *= gain;
            }
            host.answer(&left[..count], &right[..count]);
        }
    }

    #[test]
    fn processors_of_other_versions_are_noticed() {
        const IN_0_2_1: u32 = 1;
        for version in [IN_0_2_1, NAME_VERSION - 1, NAME_VERSION + 1] {
            let key = format!("test-{}-version-{version}", std::process::id());
            let is_noticed = || Live::is_other_version_there(Scope::Session, &key);
            let _own = Live::create(Scope::Session, &key).unwrap();
            assert!(!is_noticed());
            let other_name = name_in(version, Scope::Session, &key, "live");
            let other: Mapping<Layout> = Mapping::create(&other_name).unwrap();
            assert!(is_noticed(), "version {version}");
            drop(other);
            assert!(!is_noticed());
        }
    }

    #[test]
    fn plugins_answer_one_block_later() {
        let live = live("answers");
        let mut send = PluginSend::new(FRAMES, 48_000.0);
        let mut host = PluginReceive::start(&live, 0);
        for number in 0..60 {
            let mut sound = block(number);
            send.process(&live, true, &mut sound, 2);
            answer_all(&mut host, 0.5);
            if number > 5 {
                let expected: Vec<f32> = block(number - 1).iter().map(|s| s * 0.5).collect();
                let worst = (sound.iter().zip(&expected))
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0, f32::max);
                assert!(worst < 1e-4, "block {number} is off by {worst}");
            }
        }
        assert!(live.late_answers() <= 1);
    }

    #[test]
    fn a_device_that_fetches_two_blocks_at_once_gets_all_answers() {
        let live = live("pairs");
        let mut send = PluginSend::new(FRAMES, 48_000.0);
        let mut host = PluginReceive::start(&live, 0);
        for number in 0..60 {
            let mut sound = vec![0.5; FRAMES * 2];
            send.process(&live, true, &mut sound, 2);
            if number % 2 == 1 {
                answer_all(&mut host, 0.5);
            }
            if number > 5 {
                let worst = sound.iter().map(|s| (s - 0.25).abs()).fold(0.0, f32::max);
                assert!(worst < 1e-3, "block {number} is off by {worst}");
            }
        }
        assert_eq!(live.late_answers(), 0);
        assert_eq!(send.delay_frames(), FRAMES * 2);
    }

    #[test]
    fn a_new_host_takes_over_without_stale_sound() {
        let live = live("takeover");
        let mut send = PluginSend::new(FRAMES, 48_000.0);
        let mut run = |host: Option<&mut PluginReceive>| {
            let mut sound = vec![0.5; FRAMES * 2];
            send.process(&live, true, &mut sound, 2);
            host.into_iter().for_each(|host| answer_all(host, 1.0));
            let worst = sound.iter().map(|s| (s - 0.5).abs()).fold(0.0, f32::max);
            assert!(worst < 1e-3, "off by {worst}");
        };
        run(None);
        run(None);
        for _ in 0..3 {
            let mut host = PluginReceive::start(&live, 0);
            for _ in 0..5 {
                run(Some(&mut host));
            }
            run(None);
        }
    }

    #[test]
    fn a_stuck_host_never_silences_the_sound() {
        let live = live("stuck");
        let mut send = PluginSend::new(FRAMES, 48_000.0);
        let host = PluginReceive::start(&live, 0);
        for number in 0..PATIENCE as usize + 10 {
            let mut sound = block(number);
            send.process(&live, true, &mut sound, 2);
            if number > 5 {
                assert!(sound.iter().any(|s| s.abs() > 0.5), "silence at {number}");
            }
        }
        assert!(!host.is_wanted());
        let mut sound = block(500);
        send.process(&live, true, &mut sound, 2);
        send.process(&live, true, &mut sound, 2);
        let mut straight = block(501);
        send.process(&live, true, &mut straight, 2);
        let worst = (straight.iter().zip(&block(501)))
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(worst < 1e-3, "still delayed: off by {worst}");
    }

    #[test]
    fn memory_somebody_still_looks_at_can_be_used_again() {
        let window = live("again");
        let key = format!("test-{}-again", std::process::id());
        let again = Live::create(Scope::Session, &key).unwrap();
        again.write_tap(Tap::After, &[0.5; 2], 2);
        again.advance(1, 0.0);
        assert_eq!(window.position(), 1);
    }

    #[test]
    fn taps_show_the_newest_sound_and_one_owner_at_a_time() {
        let live = live("taps");
        live.write_tap(Tap::Before, &[0.25, 0.75, 1.0, 0.0], 2);
        live.advance(2, 0.1);
        let mut newest = [9.0; 3];
        live.read_tap(Tap::Before, &mut newest);
        assert_eq!(newest, [0.0, 0.5, 0.5]);

        let shape = live.shape();
        assert!(!live.claim(2, shape));
        live.release(1);
        assert!(live.claim(2, shape));
        live.take_over(3, shape);
        assert!(live.is_claimed_by(3) && !live.is_claimed_by(2));
    }
}
