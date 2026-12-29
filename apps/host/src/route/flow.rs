//! The thread the sound goes through.

use std::io;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{AcqRel, Acquire, Release};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use devices::Com;
use devices::stream::{CHANNELS, Capture, Packet, SAMPLE_RATE, Trouble, now};
use dsp::Processor;
use link::{Event, Live, LiveShape, Scope, SettingsFile, Tap, Wait};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::core::{Result as WindowsResult, w};

use super::output::Output;
use crate::board::BoardAudio;
use crate::rack::{MAX_BLOCK, RackAudio};

/// Devices bring 10 ms at a time.
const USUAL_BLOCK: usize = SAMPLE_RATE as usize / 100;
/// A microphone that records brings sound all the time, even when it is quiet.
const PATIENCE: Duration = Duration::from_secs(2);

/// Only one of these runs per device and process.
const LIVE_OWNER: u32 = 1;

/// Why the sound stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Microphone(Trouble),
    Output(Trouble),
    /// The microphone is there but brings nothing.
    Silent,
}

/// What happens to the sound on its way.
pub struct Effects {
    processor: Processor,
    settings: SettingsFile,
    settings_seen: Option<u32>,
    plugins: RackAudio,
    board: BoardAudio,
    left: Box<[f32]>,
    right: Box<[f32]>,
    live: Live,
}

impl Effects {
    pub fn new(
        device: &str,
        plugins: RackAudio,
        board: BoardAudio,
        is_mono: bool,
    ) -> io::Result<Effects> {
        let settings = SettingsFile::open_or_create(&link::virtual_key(device))?;
        let settings_seen = settings.sequence();
        let sound = settings.read();
        let channels = if is_mono { 1 } else { CHANNELS };
        let start = sound.unwrap_or_default();
        let live = Live::create(Scope::Session, &link::device_key(device))?;
        let shape = LiveShape {
            sample_rate: SAMPLE_RATE,
            channels: CHANNELS as u32,
        };
        live.claim(LIVE_OWNER, shape);
        plugins.set_sample_rate(SAMPLE_RATE);
        Ok(Effects {
            processor: Processor::new(SAMPLE_RATE, channels, USUAL_BLOCK, &start),
            settings,
            settings_seen: sound.map(|_| settings_seen),
            plugins,
            board,
            left: vec![0.0; MAX_BLOCK].into_boxed_slice(),
            right: vec![0.0; MAX_BLOCK].into_boxed_slice(),
            live,
        })
    }

    fn follow_settings(&mut self) {
        let sequence = self.settings.sequence();
        if self.settings_seen == Some(sequence) {
            return;
        }
        if let Some(sound) = self.settings.read() {
            self.processor.set(&sound);
            self.settings_seen = Some(sequence);
        }
    }

    /// Works in place on at most [`MAX_BLOCK`] frames of interleaved stereo.
    fn process(&mut self, sound: &mut [f32], is_mono: bool) {
        let started = now();
        self.follow_settings();
        self.live.write_tap(Tap::Before, sound, CHANNELS);

        let frames = sound.len() / CHANNELS;
        let (left, right) = (&mut self.left[..frames], &mut self.right[..frames]);
        let (pairs, _) = sound.as_chunks_mut::<CHANNELS>();
        if is_mono {
            for (l, pair) in left.iter_mut().zip(&*pairs) {
                *l = pair[0];
            }
            self.processor.process(left);
            right.copy_from_slice(left);
        } else {
            self.processor.process(pairs.as_flattened_mut());
            for ((l, r), pair) in left.iter_mut().zip(&mut *right).zip(&*pairs) {
                [*l, *r] = *pair;
            }
        }
        self.plugins.process(left, right);
        for sample in left.iter_mut().chain(&mut *right) {
            // One bad number from a plugin would stay in every filter that comes after.
            *sample = if sample.is_finite() { *sample } else { 0.0 };
        }
        self.board.mix(left, right, SAMPLE_RATE, false);
        for ((l, r), pair) in left.iter().zip(&*right).zip(pairs) {
            *pair = [*l, *r];
        }

        self.live.write_tap(Tap::After, sound, CHANNELS);
        let available = frames as f64 / f64::from(SAMPLE_RATE);
        let load = (now() - started) / available;
        self.live.advance(frames, load as f32);
    }
}

impl Drop for Effects {
    fn drop(&mut self) {
        self.live.release(LIVE_OWNER);
    }
}

/// Passes an output to the thread and its old one back, without the thread ever waiting.
#[derive(Default)]
pub struct Handover {
    outputs: Mutex<Option<Output>>,
    is_new: AtomicBool,
    is_broken: AtomicBool,
}

impl Handover {
    /// Replaces the second output, or just ends it.
    pub fn give(&self, output: Option<Output>) {
        let mut outputs = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        *outputs = output;
        self.is_broken.store(false, Release);
        self.is_new.store(true, Release);
    }

    /// Closes the output that was replaced, which would keep its device busy.
    pub fn close_old(&self) {
        let mut outputs = self.outputs.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_new.load(Acquire) {
            *outputs = None;
        }
    }

    /// Whether the second output ended by itself since it was given.
    pub fn is_broken(&self) -> bool {
        self.is_broken.load(Acquire)
    }

    fn take(&self, current: &mut Option<Output>) {
        if !self.is_new.load(Acquire) {
            return;
        }
        // Whatever is given back here gets closed by `close_old`, the next `give`, or at the end.
        if let Ok(mut outputs) = self.outputs.try_lock()
            && self.is_new.swap(false, AcqRel)
        {
            std::mem::swap(&mut *outputs, current);
        }
    }
}

/// Where the sound comes from and goes to.
pub struct Way {
    pub capture: Capture,
    pub effects: Option<Effects>,
    pub output: Output,
    /// People can listen in here.
    pub second: Arc<Handover>,
    #[cfg(test)]
    pub probe: Option<super::tests::Probe>,
}

/// Runs until it is dropped or something goes wrong.
pub struct Flow {
    stop: Arc<Event>,
    playing: Arc<Event>,
    ended: Arc<Event>,
    thread: Option<JoinHandle<Result<(), Fault>>>,
}

impl Flow {
    pub fn start(way: Way) -> io::Result<Flow> {
        let stop = Arc::new(Event::new()?);
        let playing = Arc::new(Event::new()?);
        let ended = Arc::new(Event::new()?);
        let is_playing = playing.clone();
        let (stopped, end) = (stop.clone(), SetOnDrop(ended.clone()));
        let thread = std::thread::Builder::new()
            .name("sound".into())
            .spawn(move || {
                let _end = end;
                let _com = Com::start();
                let _priority = Priority::raise();
                way.run(&stopped, &is_playing)
            })?;
        Ok(Flow {
            stop,
            playing,
            ended,
            thread: Some(thread),
        })
    }

    /// Set when the first sound has gone all the way.
    pub fn playing(&self) -> &Event {
        &self.playing
    }

    /// Set when the sound has stopped by itself.
    pub fn ended(&self) -> &Event {
        &self.ended
    }

    /// Why it stopped. Waits for that if it hasn't.
    pub fn fault(mut self) -> Fault {
        let result = self.thread.take().map(JoinHandle::join);
        match result {
            Some(Ok(Err(fault))) => fault,
            _ => Fault::Silent,
        }
    }
}

impl Drop for Flow {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct SetOnDrop(Arc<Event>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.set();
    }
}

impl Way {
    fn run(self, stop: &Event, playing: &Event) -> Result<(), Fault> {
        let mut capture = self.capture;
        #[cfg(test)]
        let (clock, log) = self.probe.map(|probe| (probe.clock, probe.log)).unzip();
        let mut path = Path {
            is_mono: capture.is_mono(),
            effects: self.effects,
            block: vec![0.0; MAX_BLOCK * CHANNELS].into_boxed_slice(),
            output: self.output,
            second: None,
            handover: self.second,
            #[cfg(test)]
            clock,
            #[cfg(test)]
            log,
        };
        let microphone = |error| Fault::Microphone(Trouble::from(&error));
        let output = |error| Fault::Output(Trouble::from(&error));
        capture.start().map_err(microphone)?;
        let mut is_playing = false;
        let mut last_sound = Instant::now();
        loop {
            match path.wait(stop, capture.ready()) {
                Ok(Wait::Set(0)) => return Ok(()),
                Ok(Wait::Set(1)) => {}
                Ok(Wait::Set(_)) if last_sound.elapsed() < PATIENCE => {
                    path.look().map_err(output)?;
                    continue;
                }
                _ => return Err(Fault::Silent),
            }
            path.handover.take(&mut path.second);
            let mut result = Ok(());
            let mut has_sound = false;
            let read = capture.read(|packet| {
                has_sound = true;
                if result.is_ok() {
                    result = path.pass_on(packet);
                }
            });
            read.map_err(microphone)?;
            result.map_err(output)?;
            if has_sound {
                last_sound = Instant::now();
            } else if last_sound.elapsed() > PATIENCE {
                return Err(Fault::Silent);
            }
            if has_sound && !is_playing {
                is_playing = true;
                playing.set();
            }
        }
    }
}

/// Everything after the microphone.
struct Path {
    is_mono: bool,
    effects: Option<Effects>,
    block: Box<[f32]>,
    output: Output,
    second: Option<Output>,
    handover: Arc<Handover>,
    #[cfg(test)]
    clock: Option<super::tests::Clock>,
    #[cfg(test)]
    log: Option<Arc<Mutex<super::tests::Log>>>,
}

impl Path {
    /// 0 for `stop`, 1 for `recorded`, more when an output wants to look.
    fn wait(&self, stop: &Event, recorded: &Event) -> io::Result<Wait> {
        let second = self.second.as_ref().and_then(Output::wants_look);
        let mut events = [stop; 4];
        let mut count = 1;
        for event in [Some(recorded), self.output.wants_look(), second]
            .into_iter()
            .flatten()
        {
            events[count] = event;
            count += 1;
        }
        Event::wait_any(&events[..count], Some(PATIENCE.as_millis() as u32))
    }

    fn look(&mut self) -> WindowsResult<()> {
        if let Some(second) = &mut self.second
            && second.look().is_err()
        {
            self.handover.is_broken.store(true, Release);
        }
        self.output.look()
    }

    fn pass_on(&mut self, packet: Packet) -> WindowsResult<()> {
        #[cfg(test)]
        let packet = match &mut self.clock {
            Some(clock) => clock.recorded(packet),
            None => packet,
        };
        let mut recorded_at = packet.recorded_at;
        for part in packet.sound.chunks(self.block.len()) {
            let block = &mut self.block[..part.len()];
            block.copy_from_slice(part);
            if let Some(effects) = &mut self.effects {
                effects.process(block, self.is_mono);
            }
            let waited = now() - recorded_at;
            let _delay = self.output.play(block, waited)?;
            #[cfg(test)]
            if let Some(log) = &self.log {
                log.lock()
                    .unwrap()
                    .played(waited, _delay, self.output.gaps());
            }
            if let Some(second) = &mut self.second
                && !self.handover.is_broken()
                && second.play(block, now() - recorded_at).is_err()
            {
                self.handover.is_broken.store(true, Release);
            }
            recorded_at += (part.len() / CHANNELS) as f64 / f64::from(SAMPLE_RATE);
        }
        Ok(())
    }
}

/// Lets Windows run this thread before ordinary ones, like every program that plays sound.
pub(super) struct Priority(Option<HANDLE>);

impl Priority {
    pub(super) fn raise() -> Priority {
        let mut index = 0;
        // SAFETY: a valid name and place to write to.
        Priority(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }.ok())
    }
}

impl Drop for Priority {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            // SAFETY: from `raise`, on this same thread, and used once.
            let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use chain::message::SoundboardSettings;

    use super::*;
    use crate::board::Board;

    #[test]
    fn sounds_go_into_the_cable_too() {
        let device = format!("test-cable-sounds-{}", std::process::id());
        let plugins = RackAudio::default();
        let mut board = Board::new(plugins.clone());
        let settings = SoundboardSettings {
            gain: 1.0,
            listen: false,
        };
        board.set(&device, Some(settings), Vec::new());
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/sounds/tests/files/tone.flac"
        );
        for is_mono in [true, false] {
            let mut effects =
                Effects::new(&device, plugins.clone(), board.audio(), is_mono).unwrap();
            let mut block = [0.0; USUAL_BLOCK * CHANNELS];
            effects.process(&mut block, is_mono);
            board.press("tone", file.as_ref(), sounds::Clip::default());
            let mut loudest = [0.0f32; CHANNELS];
            for _ in 0..80 {
                block.fill(0.0);
                effects.process(&mut block, is_mono);
                for frame in block.as_chunks::<CHANNELS>().0 {
                    loudest = std::array::from_fn(|side| loudest[side].max(frame[side].abs()));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            // A cable has two sides, whatever the microphone has.
            assert!((loudest[0] - 0.5).abs() < 0.01, "{loudest:?}");
            assert!((loudest[1] - 0.25).abs() < 0.01, "{loudest:?}");
        }
        let _ = std::fs::remove_file(SettingsFile::path(&link::virtual_key(&device)));
    }
}
