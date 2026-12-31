//! Hears what other programs play and puts it into a feed, as streaming apps do.

use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use chain::message::AppSettings;
use devices::stream::SAMPLE_RATE;
use devices::{AppCapture, Com, process_ids_of};
use link::{Event, Wait};
use sounds::{Feed, Live};

/// How often to look for copies of a program that started or ended.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// Each takes a seat of the feed, which has a few more for those that fade out.
const MOST_PROCESSES: usize = 8;

/// A process to hear, and how loud.
#[derive(Clone)]
struct Wanted {
    app: AppSettings,
    process_id: u32,
}

/// What the two threads share.
struct Shared {
    apps: Mutex<Vec<AppSettings>>,
    /// The newest answer of the thread that looks for processes, until it is taken.
    found: Mutex<Option<Vec<Wanted>>>,
    /// Wakes the thread that looks.
    changed: Event,
    /// Wakes the thread that hears.
    has_found: Event,
    stop: AtomicBool,
}

/// Hears the programs it is given until it is dropped. Looking for their processes takes up to a
/// tenth of a second, so a thread of its own does it, and the one that hears never misses a beat.
pub struct AppListener {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

impl AppListener {
    pub fn start(feed: Arc<Feed>, apps: Vec<AppSettings>) -> std::io::Result<AppListener> {
        let shared = Arc::new(Shared {
            apps: Mutex::new(apps),
            found: Mutex::new(None),
            changed: Event::new()?,
            has_found: Event::new()?,
            stop: AtomicBool::new(false),
        });
        let mut listener = AppListener {
            shared: shared.clone(),
            threads: Vec::new(),
        };
        let looking = shared.clone();
        listener.threads.push(
            thread::Builder::new()
                .name("app finder".into())
                .spawn(move || look_for_processes(&looking))?,
        );
        let hearing = Hearing::new(shared, feed);
        listener.threads.push(
            thread::Builder::new()
                .name("app audio".into())
                .spawn(move || hearing.run())?,
        );
        Ok(listener)
    }

    pub fn set(&self, apps: Vec<AppSettings>) {
        *lock(&self.shared.apps) = apps;
        self.shared.changed.set();
    }
}

impl Drop for AppListener {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        self.shared.changed.set();
        self.shared.has_found.set();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn look_for_processes(shared: &Shared) {
    let _com = Com::start();
    while !shared.stop.load(Relaxed) {
        let apps = lock(&shared.apps).clone();
        let mut found = Vec::new();
        for app in apps {
            for process_id in process_ids_of(&app.exe) {
                if found.len() < MOST_PROCESSES {
                    let app = app.clone();
                    found.push(Wanted { app, process_id });
                }
            }
        }
        *lock(&shared.found) = Some(found);
        shared.has_found.set();
        shared.changed.wait(LOOK_AGAIN.as_millis() as u32);
    }
}

/// One process that is heard.
struct Heard {
    exe: String,
    process_id: u32,
    capture: AppCapture,
    live: Live,
}

struct Hearing {
    shared: Arc<Shared>,
    feed: Arc<Feed>,
    heard: Vec<Heard>,
    /// Processes that couldn't be heard, so they are tried only once.
    failed: BTreeSet<u32>,
}

impl Hearing {
    fn new(shared: Arc<Shared>, feed: Arc<Feed>) -> Hearing {
        Hearing {
            shared,
            feed,
            heard: Vec::new(),
            failed: BTreeSet::new(),
        }
    }

    fn run(mut self) {
        let _com = Com::start();
        while !self.shared.stop.load(Relaxed) {
            let mut events = vec![&self.shared.has_found];
            events.extend(self.heard.iter().map(|heard| heard.capture.ready()));
            let woke = Event::wait_any(&events, None);
            drop(events);
            match woke {
                Ok(Wait::Set(0)) => {
                    let found = lock(&self.shared.found).take();
                    if let Some(found) = found {
                        self.hear_only(found);
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("Couldn't wait for other programs' sound: {error}");
                    thread::sleep(LOOK_AGAIN);
                }
            }
            self.pass_on();
        }
    }

    fn hear_only(&mut self, wanted: Vec<Wanted>) {
        let is_wanted = |heard: &Heard| {
            let is_it = |it: &Wanted| it.app.exe == heard.exe && it.process_id == heard.process_id;
            wanted.iter().any(is_it)
        };
        self.heard.retain(is_wanted);
        (self.failed).retain(|id| wanted.iter().any(|it| it.process_id == *id));
        for Wanted { app, process_id } in wanted {
            let found = (self.heard.iter_mut()).find(|heard| heard.process_id == process_id);
            if let Some(heard) = found {
                heard.live.set_gain(app.gain);
            } else if !self.failed.contains(&process_id) {
                match hear(&app.exe, process_id, &self.feed) {
                    Ok(mut heard) => {
                        heard.live.set_gain(app.gain);
                        self.heard.push(heard);
                    }
                    Err(error) => {
                        eprintln!("Couldn't hear {} ({process_id}): {error}", app.exe);
                        self.failed.insert(process_id);
                    }
                }
            }
        }
    }

    fn pass_on(&mut self) {
        let mut lost = Vec::new();
        for (index, heard) in self.heard.iter_mut().enumerate() {
            let live = &mut heard.live;
            let read = (heard.capture).read(|samples| live.push(samples.as_chunks().0));
            if let Err(error) = read {
                let (exe, id) = (&heard.exe, heard.process_id);
                eprintln!("Lost the sound of {exe} ({id}): {error}");
                lost.push(index);
            }
        }
        for index in lost.into_iter().rev() {
            let heard = self.heard.remove(index);
            self.failed.insert(heard.process_id);
        }
    }
}

fn hear(exe: &str, process_id: u32, feed: &Arc<Feed>) -> windows::core::Result<Heard> {
    let capture = AppCapture::open(process_id)?;
    capture.start()?;
    Ok(Heard {
        exe: exe.to_owned(),
        process_id,
        capture,
        live: Live::new(feed.clone(), SAMPLE_RATE),
    })
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;
    use std::time::Instant;

    use devices::stream::Playback;
    use sounds::Mixer;

    use super::*;

    const BLOCK: usize = 480;

    /// Plays a tone into Steam's speakers from this process, and hears it the way the host hears
    /// other programs. Only when asked for: `cargo test -p purrametric-host -- --ignored app_audio`
    #[test]
    #[ignore = "plays into a virtual device"]
    fn a_program_is_heard_at_its_volume_without_gaps() {
        let _com = Com::start();
        let speakers = (devices::list().unwrap().into_iter())
            .find(|it| it.name.contains("Steam Streaming Speakers"))
            .expect("Steam's speakers are installed");
        let is_free = !speakers.is_default
            && !devices::is_default_output(&speakers.id)
            && !devices::is_used_by_others(&speakers.id).unwrap();
        assert!(is_free, "Steam's speakers are in use");

        let stop = Arc::new(AtomicBool::new(false));
        let player = thread::spawn({
            let stop = stop.clone();
            move || {
                let _com = Com::start();
                let mut playback = Playback::open(&speakers.id).unwrap();
                playback.start().unwrap();
                let mut at = 0;
                while !stop.load(Relaxed) {
                    let block: Vec<f32> = (at..at + BLOCK)
                        .flat_map(|frame| {
                            let turn = frame as f32 / SAMPLE_RATE as f32 * 440.0 * TAU;
                            [0.5 * turn.sin(); 2]
                        })
                        .collect();
                    at += playback.write(&block).unwrap();
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });

        let feed = Arc::new(Feed::new(SAMPLE_RATE));
        let mut mixer = Mixer::new(feed.clone());
        let shared = Arc::new(Shared {
            apps: Mutex::new(Vec::new()),
            found: Mutex::new(None),
            changed: Event::new().unwrap(),
            has_found: Event::new().unwrap(),
            stop: AtomicBool::new(false),
        });
        let app = AppSettings {
            exe: "this test".into(),
            gain: 0.5,
        };
        let process_id = std::process::id();
        *lock(&shared.found) = Some(vec![Wanted { app, process_id }]);
        shared.has_found.set();
        let hearing = thread::spawn({
            let shared = shared.clone();
            move || Hearing::new(shared, feed).run()
        });

        // Listens the way a microphone's sound does, a block every ten milliseconds.
        let mut heard = Vec::new();
        let started = Instant::now();
        for number in 1..=200 {
            let (mut left, mut right) = ([0.0; BLOCK], [0.0; BLOCK]);
            mixer.mix(&mut left, &mut right, SAMPLE_RATE, false);
            heard.extend(left);
            let due = Duration::from_millis(10 * number);
            thread::sleep(due.saturating_sub(started.elapsed()));
        }
        shared.stop.store(true, Relaxed);
        shared.has_found.set();
        hearing.join().unwrap();
        stop.store(true, Relaxed);
        player.join().unwrap();

        let first = heard
            .iter()
            .position(|it| it.abs() > 0.01)
            .expect("heard nothing");
        assert!(first < SAMPLE_RATE as usize / 2, "late by {first} frames");
        let settled = &heard[first + BLOCK * 10..];
        for block in settled.as_chunks::<BLOCK>().0 {
            let loudest = block.iter().fold(0.0f32, |most, it| most.max(it.abs()));
            assert!((loudest - 0.25).abs() < 0.02, "a block at {loudest}");
        }
    }
}
