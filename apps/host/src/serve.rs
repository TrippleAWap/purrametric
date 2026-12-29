//! Answers the audio engine, which sends its sound here for the plugins and the soundboard.

use std::io;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use devices::AudioPriority;
use link::{Event, Live, LiveShape, PluginReceive, Scope, Wait, device_key};

use crate::board::BoardAudio;
use crate::rack::{MAX_BLOCK, RackAudio};

/// How often to look whether the audio engine has started a stream for the first time, or has
/// given up on us. It can't tell us either.
const LOOK_EVERY_MS: u32 = 1000;

/// Runs until it is dropped.
pub struct Server {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn start(
        scope: Scope,
        device: &str,
        plugins: RackAudio,
        board: BoardAudio,
    ) -> io::Result<Server> {
        let stop = Arc::new(Event::new()?);
        let key = device_key(device);
        let thread = thread::Builder::new().name("plugins".into()).spawn({
            let stop = stop.clone();
            move || {
                let _priority = AudioPriority::take();
                if let Err(problem) = serve(scope, &key, plugins, board, &stop) {
                    eprintln!("The audio engine gets no answers any more: {problem}");
                }
            }
        })?;
        Ok(Server {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(
    scope: Scope,
    key: &str,
    mut plugins: RackAudio,
    mut board: BoardAudio,
    stop: &Event,
) -> io::Result<()> {
    // Once opened it stays the same: a new audio engine finds this memory and goes on with it.
    let live = loop {
        match Live::open(scope, key) {
            Ok(live) => break live,
            Err(_) if stop.wait(LOOK_EVERY_MS) => return Ok(()),
            Err(_) => {}
        }
    };
    let changed = plugins.clone();
    let events = [stop, changed.changed(), live.wake()];
    loop {
        let (epoch, shape) = (live.epoch(), live.shape());
        if epoch != 0 && is_sane(shape.sample_rate) {
            plugins.set_sample_rate(shape.sample_rate);
            if (plugins.is_ready_for(shape.sample_rate) || board.is_on())
                && !answer(&live, epoch, shape, &mut plugins, &mut board, &events)?
            {
                return Ok(());
            }
        }
        if live.epoch() == epoch && Event::wait_any(&events, Some(LOOK_EVERY_MS))? == Wait::Set(0) {
            return Ok(());
        }
    }
}

/// Runs one stream until it changes or there is nothing to do for it any more. False when it is
/// time to stop.
fn answer(
    live: &Live,
    epoch: u32,
    shape: LiveShape,
    plugins: &mut RackAudio,
    board: &mut BoardAudio,
    events: &[&Event; 3],
) -> io::Result<bool> {
    let (mut left, mut right) = ([0.0; MAX_BLOCK], [0.0; MAX_BLOCK]);
    let mut exchange = PluginReceive::start(live, plugins.latency_frames());
    let rate = shape.sample_rate;
    while exchange.is_wanted()
        && live.epoch() == epoch
        && (plugins.is_ready_for(rate) || board.is_on())
    {
        if Event::wait_any(events, Some(LOOK_EVERY_MS))? == Wait::Set(0) {
            return Ok(false);
        }
        exchange.set_latency(plugins.latency_frames());
        loop {
            let frames = exchange.take(&mut left, &mut right);
            if frames == 0 {
                break;
            }
            let (left, right) = (&mut left[..frames], &mut right[..frames]);
            if plugins.is_ready_for(rate) {
                plugins.process(left, right);
            }
            board.mix(left, right, rate, shape.channels == 1);
            exchange.answer(left, right);
        }
    }
    Ok(true)
}

/// The rate comes from shared memory, where anything could be.
fn is_sane(sample_rate: u32) -> bool {
    (8_000..=768_000).contains(&sample_rate)
}
