//! Takes a microphone's sound somewhere else: to a virtual microphone, or to the user's ears.

mod flow;
mod output;
#[cfg(test)]
mod tests;

use std::io;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chain::Flow as Direction;
use chain::message::Routing;
use devices::stream::{Capture, Trouble};
use devices::{Cable, Com, Users, Watch};
use link::{Event, Wait};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::core::Result as WindowsResult;

use crate::board::BoardAudio;
use crate::rack::RackAudio;
use flow::{Effects, Fault, Flow, Handover, Way};
use output::Output;

const NO_CABLE: &str = "A virtual microphone needs a virtual cable, and there is none on this PC \
    yet. Install one, such as VB-CABLE, and this starts by itself.";
const CABLE_GONE: &str = "The virtual cable you chose isn't there any more. Choose another one, or \
    install it again.";
const CABLE_IS_THIS_MICROPHONE: &str = "This microphone is the end of the virtual cable itself, \
    so the sound would go round in circles. Choose your real microphone.";
const CABLE_IS_OUTPUT: &str = "The virtual cable is set as this PC's output, so everything you \
    play would end up in your microphone. Choose your speakers or headphones as the output in \
    Windows' sound settings.";
const CABLE_TAKEN: &str = "Another app has the virtual cable all to itself. Close that app, or \
    choose another cable.";
const MICROPHONE_GONE: &str = "The microphone isn't connected. This goes on as soon as it is back.";
const MICROPHONE_TAKEN: &str = "Another app has the microphone all to itself. Close that app to \
    go on.";
const MICROPHONE_FORBIDDEN: &str = "Windows doesn't let apps use the microphone. Turn on \
    \"Microphone access\" and \"Let desktop apps access your microphone\" in Settings, under \
    Privacy & security, Microphone.";
const MICROPHONE_SILENT: &str = "No sound comes from the microphone. Try to unplug it and plug it \
    in again.";
const OUTPUT_GONE: &str = "There is nothing to hear yourself on. Connect speakers or headphones.";
const OUTPUT_TAKEN: &str = "Another app has your speakers or headphones all to itself, so you \
    can't hear yourself. Close that app to go on.";
const OUTPUT_IS_THIS_MICROPHONE: &str = "What this PC plays goes into this microphone, so the \
    sound would go round in circles. Choose your speakers or headphones as the output in Windows' \
    sound settings.";

/// Short breaks between recordings aren't worth closing the microphone for.
const LINGER: Duration = Duration::from_secs(3);
/// Looks again without having been told, in case Windows forgot to tell.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(3);
/// Devices that change their format or wake up with the PC are gone for a moment.
const COMING_BACK: Duration = Duration::from_millis(300);
/// Sound that ran for less than this doesn't count as having worked.
const PROVEN: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// Does the whole chain and plays the result into a virtual cable: the one with this playback
    /// id, or the first one there is.
    FeedCable {
        cable: Option<String>,
        monitor: bool,
    },
    /// Plays what comes from the microphone on the default output, so people can hear
    /// themselves. The audio engine has done the rest already.
    Monitor,
}

/// Runs until it is dropped.
pub struct Router {
    stop: Arc<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Router {
    /// `report` is called from another thread, only when something changes.
    pub fn start(
        microphone: &str,
        job: Job,
        plugins: RackAudio,
        board: BoardAudio,
        report: impl Fn(Routing) + Send + 'static,
    ) -> io::Result<Router> {
        Router::start_at(Places::default(), microphone, job, plugins, board, report)
    }

    fn start_at(
        places: Places,
        microphone: &str,
        job: Job,
        plugins: RackAudio,
        board: BoardAudio,
        report: impl Fn(Routing) + Send + 'static,
    ) -> io::Result<Router> {
        let stop = Arc::new(Event::new()?);
        let supervisor = Supervisor {
            microphone: microphone.to_owned(),
            job,
            plugins,
            board,
            places,
            report: Box::new(report),
            last_report: None,
            stop: stop.clone(),
            devices_changed: Arc::new(Event::new()?),
            users_changed: Arc::new(Event::new()?),
        };
        let thread = std::thread::Builder::new()
            .name("route".into())
            .spawn(move || supervisor.run())?;
        Ok(Router {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Finds the devices around the microphone. Tests put others in their place, since nobody wants
/// to hear a test on their speakers.
#[derive(Default)]
struct Places {
    #[cfg(test)]
    fake: Option<tests::FakePlaces>,
}

impl Places {
    fn cables(&self) -> Vec<Cable> {
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            return fake.cables.clone();
        }
        devices::cables().unwrap_or_default()
    }

    fn output(&self) -> Option<String> {
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            return fake.output();
        }
        devices::default_device(Direction::Playback)
    }

    fn is_output(&self, id: &str) -> bool {
        #[cfg(test)]
        if let Some(fake) = &self.fake {
            return fake.output().as_deref() == Some(id);
        }
        devices::is_default_output(id)
    }
}

struct Problem {
    reason: String,
    /// It worked until now, so it may well work again in a moment.
    is_new: bool,
}

impl From<&str> for Problem {
    fn from(reason: &str) -> Problem {
        Problem {
            reason: reason.to_owned(),
            is_new: false,
        }
    }
}

enum End {
    Stopped,
    /// Other devices, or nobody records any more: have another look at everything.
    LookAgain,
}

struct Supervisor {
    microphone: String,
    job: Job,
    plugins: RackAudio,
    board: BoardAudio,
    places: Places,
    report: Box<dyn Fn(Routing) + Send>,
    last_report: Option<Routing>,
    stop: Arc<Event>,
    devices_changed: Arc<Event>,
    users_changed: Arc<Event>,
}

impl Supervisor {
    fn run(mut self) {
        let _com = Com::start();
        let changed = self.devices_changed.clone();
        let _watch = Watch::start(move || changed.set());
        loop {
            let pause = match self.work() {
                Ok(End::Stopped) => return,
                Ok(End::LookAgain) => continue,
                Err(problem) if problem.is_new => COMING_BACK,
                Err(problem) => {
                    self.tell(Routing::Failed {
                        reason: problem.reason,
                    });
                    RETRY
                }
            };
            if let Ok(Wait::Set(0)) = wait(&[&self.stop, &self.devices_changed], pause) {
                return;
            }
        }
    }

    fn tell(&mut self, routing: Routing) {
        if self.last_report.as_ref() != Some(&routing) {
            (self.report)(routing.clone());
            self.last_report = Some(routing);
        }
    }

    fn work(&mut self) -> Result<End, Problem> {
        if !devices::is_active(&self.microphone) {
            return Err(MICROPHONE_GONE.into());
        }
        match self.job.clone() {
            Job::FeedCable { cable, monitor } => self.feed(cable.as_deref(), monitor),
            Job::Monitor => self.monitor(),
        }
    }

    fn monitor(&mut self) -> Result<End, Problem> {
        let output = self.places.output().ok_or(OUTPUT_GONE)?;
        if self.is_heard_by_microphone(&output) {
            return Err(OUTPUT_IS_THIS_MICROPHONE.into());
        }
        let way = Way {
            capture: Capture::open(&self.microphone).map_err(|e| microphone(Trouble::from(&e)))?,
            effects: None,
            output: Output::open(&output).map_err(|e| listening(Trouble::from(&e)))?,
            second: Arc::default(),
            #[cfg(test)]
            probe: self.probe(),
        };
        let flow = Flow::start(way).map_err(unexpected)?;
        let started = Instant::now();
        let Some(flow) = self.until_heard(flow, started, listening)? else {
            return Ok(End::Stopped);
        };
        self.tell(Routing::Running);
        loop {
            let events = [&*self.stop, flow.ended(), &self.devices_changed];
            match wait(&events, LOOK_AGAIN) {
                Ok(Wait::Set(0)) => return Ok(End::Stopped),
                Ok(Wait::Set(1)) => return Err(problem(flow.fault(), started, listening)),
                _ if self.places.output().as_ref() != Some(&output) => return Ok(End::LookAgain),
                _ => {}
            }
        }
    }

    fn feed(&mut self, wanted: Option<&str>, monitor: bool) -> Result<End, Problem> {
        let cable = self.cable(wanted)?;
        let mut users =
            (self.watch_users(&cable)).map_err(|error| cable_problem(Trouble::from(&error)))?;
        while !monitor && !self.is_used(&cable, &mut users) {
            self.tell(Routing::Waiting);
            let events = [&*self.stop, &*self.users_changed, &self.devices_changed];
            match wait(&events, LOOK_AGAIN) {
                Ok(Wait::Set(0)) => return Ok(End::Stopped),
                Ok(Wait::Set(2)) => return Ok(End::LookAgain),
                _ => {}
            }
        }

        let capture = Capture::open(&self.microphone).map_err(|e| microphone(Trouble::from(&e)))?;
        let output = Output::open(&cable.playback).map_err(|e| cable_problem(Trouble::from(&e)))?;
        let effects = Effects::new(
            &self.microphone,
            self.plugins.clone(),
            self.board.clone(),
            capture.is_mono(),
        )
        .map_err(unexpected)?;
        let second = Arc::new(Handover::default());
        let flow = Flow::start(Way {
            capture,
            effects: Some(effects),
            output,
            second: second.clone(),
            #[cfg(test)]
            probe: self.probe(),
        })
        .map_err(unexpected)?;

        let started = Instant::now();
        let Some(flow) = self.until_heard(flow, started, cable_problem)? else {
            return Ok(End::Stopped);
        };
        let mut unused_since = None;
        let mut heard_on = None;
        loop {
            if monitor {
                self.keep_audible(&second, &mut heard_on);
            } else {
                self.tell(Routing::Running);
            }
            let pause = if monitor || self.is_used(&cable, &mut users) {
                unused_since = None;
                LOOK_AGAIN
            } else {
                let since = *unused_since.get_or_insert_with(Instant::now);
                let left = LINGER.saturating_sub(since.elapsed());
                if left.is_zero() {
                    return Ok(End::LookAgain);
                }
                left
            };
            let events = [
                &*self.stop,
                flow.ended(),
                &self.users_changed,
                &self.devices_changed,
            ];
            match wait(&events, pause) {
                Ok(Wait::Set(0)) => return Ok(End::Stopped),
                Ok(Wait::Set(1)) => return Err(problem(flow.fault(), started, cable_problem)),
                Ok(Wait::Set(3)) if self.is_output(&cable) => {
                    return Err(CABLE_IS_OUTPUT.into());
                }
                _ => {}
            }
        }
    }

    fn watch_users(&self, cable: &Cable) -> WindowsResult<Users> {
        let changed = self.users_changed.clone();
        Users::watch(&cable.recording, move || changed.set())
    }

    /// Whether an app records from the cable. Nothing seen through `users` is true any more once
    /// Windows' audio service has started anew, so watching starts anew then too.
    fn is_used(&self, cable: &Cable, users: &mut Users) -> bool {
        if let Ok(is_used) = users.are_there() {
            return is_used;
        }
        let Ok(anew) = self.watch_users(cable) else {
            return false;
        };
        *users = anew;
        // When Windows can't tell, being there for nobody beats not being there.
        users.are_there().unwrap_or(true)
    }

    /// Only sound that arrives proves that it works. When none does, `flow` ends soon. `None` when
    /// it isn't wanted any more.
    fn until_heard(
        &self,
        flow: Flow,
        started: Instant,
        output: fn(Trouble) -> Problem,
    ) -> Result<Option<Flow>, Problem> {
        match Event::wait_any(&[&self.stop, flow.playing(), flow.ended()], None) {
            Ok(Wait::Set(0)) => Ok(None),
            Ok(Wait::Set(1)) => Ok(Some(flow)),
            _ => Err(problem(flow.fault(), started, output)),
        }
    }

    fn cable(&self, wanted: Option<&str>) -> Result<Cable, Problem> {
        let cables = self.places.cables();
        let cable = match wanted {
            Some(id) => cables.into_iter().find(|cable| cable.playback == id),
            None => (cables.into_iter()).find(|cable| cable.recording != self.microphone),
        };
        let Some(cable) = cable else {
            let reason = if wanted.is_some() {
                CABLE_GONE
            } else {
                NO_CABLE
            };
            return Err(reason.into());
        };
        if cable.recording == self.microphone {
            return Err(CABLE_IS_THIS_MICROPHONE.into());
        }
        if self.is_output(&cable) {
            return Err(CABLE_IS_OUTPUT.into());
        }
        Ok(cable)
    }

    fn is_output(&self, cable: &Cable) -> bool {
        cable.playback_ends().any(|id| self.places.is_output(id))
    }

    fn is_heard_by_microphone(&self, output: &str) -> bool {
        (self.places.cables().iter())
            .any(|cable| cable.recording == self.microphone && cable.takes(output))
    }

    /// Plays the sound on whatever the default output is now. The virtual microphone goes on
    /// without it when that fails.
    fn keep_audible(&mut self, second: &Handover, heard_on: &mut Option<String>) {
        let wanted = self.places.output();
        if wanted.is_some() && *heard_on == wanted && !second.is_broken() {
            second.close_old();
            self.tell(Routing::Running);
            return;
        }
        let output = match &wanted {
            Some(id) if self.is_heard_by_microphone(id) => Err(OUTPUT_IS_THIS_MICROPHONE.into()),
            Some(id) => Output::open(id).map_err(|error| listening(Trouble::from(&error))),
            None => Err(OUTPUT_GONE.into()),
        };
        match output {
            Ok(output) => {
                second.give(Some(output));
                *heard_on = wanted;
                self.tell(Routing::Running);
            }
            Err(problem) => {
                second.give(None);
                *heard_on = None;
                let reason = format!("The virtual microphone works. {}", problem.reason);
                self.tell(Routing::Failed { reason });
            }
        }
    }

    #[cfg(test)]
    fn probe(&self) -> Option<tests::Probe> {
        self.places.fake.as_ref().map(tests::FakePlaces::probe)
    }
}

fn wait(events: &[&Event], pause: Duration) -> io::Result<Wait> {
    Event::wait_any(events, Some(pause.as_millis() as u32 + 1))
}

fn problem(fault: Fault, started: Instant, output: fn(Trouble) -> Problem) -> Problem {
    let problem = match fault {
        Fault::Microphone(trouble) => microphone(trouble),
        Fault::Output(trouble) => output(trouble),
        Fault::Silent => MICROPHONE_SILENT.into(),
    };
    Problem {
        is_new: started.elapsed() > PROVEN,
        ..problem
    }
}

fn microphone(trouble: Trouble) -> Problem {
    match trouble {
        Trouble::Gone => MICROPHONE_GONE.into(),
        Trouble::Taken => MICROPHONE_TAKEN.into(),
        Trouble::Forbidden => MICROPHONE_FORBIDDEN.into(),
        Trouble::Unknown(code) => unknown("the microphone", code),
    }
}

fn cable_problem(trouble: Trouble) -> Problem {
    match trouble {
        Trouble::Gone => CABLE_GONE.into(),
        Trouble::Taken => CABLE_TAKEN.into(),
        Trouble::Forbidden => unknown("the virtual cable", E_ACCESSDENIED.0),
        Trouble::Unknown(code) => unknown("the virtual cable", code),
    }
}

fn listening(trouble: Trouble) -> Problem {
    match trouble {
        Trouble::Gone => OUTPUT_GONE.into(),
        Trouble::Taken => OUTPUT_TAKEN.into(),
        Trouble::Forbidden => unknown("your speakers or headphones", E_ACCESSDENIED.0),
        Trouble::Unknown(code) => unknown("your speakers or headphones", code),
    }
}

fn unknown(device: &str, code: i32) -> Problem {
    let reason = format!(
        "Windows couldn't open {device} (code {code:#010x}). Restarting the PC usually helps."
    );
    reason.as_str().into()
}

fn unexpected(error: io::Error) -> Problem {
    let reason = format!("This didn't start: {error}. Turn it off and on again.");
    reason.as_str().into()
}
