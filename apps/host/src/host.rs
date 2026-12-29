//! Runs the plugins of one device, its soundboard, and its virtual microphone if it has one.
//!
//! One thread owns all plugins and their windows, because plugins want that. Requests come in on
//! another one, and the sound has a third.

use std::fs::File;
use std::io::BufReader;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use chain::Flow;
use chain::message::{Report, Request, Routing, SoundboardSettings, read_line};
use link::{Event, Scope};
use sounds::Clip;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MWMO_INPUTAVAILABLE, MsgWaitForMultipleObjectsEx, PM_REMOVE,
    PeekMessageW, QS_ALLINPUT, TranslateMessage,
};

use crate::board::Board;
use crate::rack::Rack;
use crate::route::{Job, Router};
use crate::serve::Server;
use crate::{blame, pipe, process};

/// Time for saving after the window is gone. A plugin that shows a dialog would keep us forever.
const LAST_CHANCE: Duration = Duration::from_secs(10);
const RAN_OUT_OF_TIME: u32 = 72;
/// Messages to handle before looking at requests again: some plugins never stop sending them.
const MOST_MESSAGES: usize = 200;

/// `scope` is where the audio engine's sound is, which is somewhere else in tests.
pub fn run(scope: Scope) -> Result<()> {
    pipe::take_output()?;
    let input = pipe::take_input()?;
    process::welcome_plugins()?;
    process::keep_full_speed();
    blame::watch_for_hangs()?;
    let attention = Arc::new(Event::new()?);
    let requests = listen(input, attention.clone())?;
    let rack = Rack::new(attention.clone());
    let mut host = Host {
        scope,
        turn: None,
        server: None,
        routing: None,
        board: Board::new(rack.audio()),
        rack,
    };
    loop {
        let next = host.rack.look_after();
        wait_for_work(&attention, next);
        pass_on_messages(&host.rack);
        let mut waiting = Vec::new();
        let is_over = loop {
            match requests.try_recv() {
                Ok(request) => waiting.push(request),
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        if is_over {
            return Ok(());
        }
        host.handle_all(waiting);
    }
}

/// Reads requests until the window closes the pipe or is gone.
fn listen(input: File, attention: Arc<Event>) -> Result<Receiver<Request>> {
    let (sender, requests) = mpsc::channel();
    thread::Builder::new()
        .name("requests".into())
        .spawn(move || {
            let mut input = BufReader::new(input);
            while let Some(request) = read_line::<Request>(&mut input) {
                if sender.send(request).is_err() {
                    return;
                }
                attention.set();
            }
            drop(sender);
            attention.set();
            thread::sleep(LAST_CHANCE);
            blame::terminate(RAN_OUT_OF_TIME);
        })?;
    Ok(requests)
}

fn wait_for_work(attention: &Event, until: Option<Instant>) {
    let timeout = until.map_or(u32::MAX, |until| {
        let left = until.saturating_duration_since(Instant::now());
        left.as_millis().min(60_000) as u32 + 1
    });
    let events = [attention.raw()];
    // SAFETY: the event is open for the call.
    unsafe {
        MsgWaitForMultipleObjectsEx(Some(&events), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
    };
}

fn pass_on_messages(rack: &Rack) {
    let mut message = MSG::default();
    for _ in 0..MOST_MESSAGES {
        // SAFETY: a place for the message, which is then passed on as it came.
        unsafe {
            if !PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                return;
            }
            let _ = TranslateMessage(&message);
        }
        // SAFETY: as above.
        let pass_on = || unsafe { DispatchMessageW(&message) };
        match rack.owner_of(message.hwnd) {
            Some(plugin) => plugin.run(pass_on),
            None => pass_on(),
        };
    }
}

/// Fields are dropped from top to bottom: whatever has sound goes before the plugins, and the
/// next host waits until those have saved.
struct Host {
    scope: Scope,
    server: Option<Server>,
    routing: Option<(Job, Router)>,
    board: Board,
    rack: Rack,
    turn: Option<process::Turn>,
}

impl Host {
    fn handle_all(&mut self, requests: Vec<Request>) {
        // Only the newest list of plugins matters, and loading them takes a while. It goes first,
        // because the other requests may be about plugins that came with a list left out here.
        let (mut runs, others): (Vec<_>, Vec<_>) =
            (requests.into_iter()).partition(|request| matches!(request, Request::Run { .. }));
        for request in runs.pop().into_iter().chain(others) {
            self.handle(request);
        }
    }

    fn handle(&mut self, request: Request) {
        match request {
            Request::Run {
                device,
                flow,
                plugins,
                route,
                monitor,
                soundboard,
                apps,
            } => {
                if self.turn.is_none() {
                    self.turn = (process::Turn::take(&device))
                        .inspect_err(|error| eprintln!("Couldn't wait for the last host: {error}"))
                        .ok();
                }
                let is_microphone = flow == Flow::Recording;
                let feeds_cable = is_microphone && route.to_virtual_mic;
                let job = if feeds_cable {
                    Some(Job::FeedCable {
                        cable: route.cable,
                        monitor,
                    })
                } else {
                    (is_microphone && monitor).then_some(Job::Monitor)
                };
                // People who hear themselves hear the sounds there too, and not twice.
                let soundboard = soundboard.map(|settings| SoundboardSettings {
                    listen: settings.listen && !monitor,
                    ..settings
                });
                self.board.set(&device, soundboard, apps);
                // The sound first: it goes on without the plugins while they load.
                self.serve(&device, !feeds_cable);
                self.route(&device, job);
                self.rack.set_plugins(plugins);
            }
            Request::PressSound {
                sound,
                path,
                start_seconds,
                end_seconds,
                gain,
                speed,
            } => {
                let clip = Clip {
                    start_seconds,
                    end_seconds,
                    gain,
                    speed,
                };
                self.board.press(&sound, &path, clip);
            }
            Request::SoundGain { sound, gain } => self.board.set_sound_gain(&sound, gain),
            Request::StopSounds => self.board.stop_all(),
            Request::OpenEditor { plugin } => self.rack.open_editor(&plugin),
            Request::CloseEditor { plugin } => self.rack.close_editor(&plugin),
            Request::ReloadState { plugin } => self.rack.reload_state(&plugin),
        }
    }

    fn serve(&mut self, device: &str, is_needed: bool) {
        if !is_needed {
            self.server = None;
        } else if self.server.is_none() {
            self.server = Server::start(self.scope, device, self.rack.audio(), self.board.audio())
                .inspect_err(|error| eprintln!("The audio engine gets no answers: {error}"))
                .ok();
        }
    }

    fn route(&mut self, microphone: &str, job: Option<Job>) {
        if self.routing.as_ref().map(|(job, _)| job) == job.as_ref() {
            return;
        }
        self.routing = None;
        let Some(job) = job else {
            return;
        };
        let report = |routing| {
            let _ = pipe::send(&Report::Routing(routing));
        };
        match Router::start(
            microphone,
            job.clone(),
            self.rack.audio(),
            self.board.audio(),
            report,
        ) {
            Ok(router) => self.routing = Some((job, router)),
            Err(error) => report(Routing::Failed {
                reason: error.to_string(),
            }),
        }
    }
}
