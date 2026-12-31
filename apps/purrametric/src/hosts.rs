//! Keeps a `purrametric-host.exe` running for every device that needs one: for its plugins,
//! for its soundboard, or to feed a virtual microphone.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufReader, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chain::message::{
    AppSettings, Report, Request, Routing, SoundboardSettings, read_line, write_line,
};
use chain::{AppAudio, DeviceSettings, Flow, Route, Shown};
use futures::channel::mpsc::UnboundedSender;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;

use crate::app::AppEvent;
use crate::job::Job;

const MAX_CRASHES: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// How long a host may take to save its plugins' settings. The next one for the same device waits a
/// little longer than this for its turn.
const TIME_TO_SAVE: Duration = Duration::from_secs(4);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq)]
pub enum PluginState {
    Loading,
    Ready {
        latency_frames: u32,
        has_editor: bool,
    },
    Failed(String),
}

struct Host {
    child: Child,
    requests: ChildStdin,
    generation: u64,
    running: Request,
    plugins: HashMap<String, PluginState>,
    /// The plugin that ran code nobody has vouched for yet.
    suspect: Option<String>,
    routing: Option<Routing>,
    /// How often each sound plays. One that is started again fades out for a moment first.
    sounds: HashMap<String, usize>,
}

impl Host {
    /// Lets it save and end, and ends it if that takes too long.
    fn stop(self) -> io::Result<JoinHandle<()>> {
        let Host {
            mut child,
            requests,
            ..
        } = self;
        drop(requests);
        thread::Builder::new()
            .name("host stopping".into())
            .spawn(move || {
                let process = HANDLE(child.as_raw_handle());
                // SAFETY: `child` keeps the handle open.
                unsafe { WaitForSingleObject(process, TIME_TO_SAVE.as_millis() as u32) };
                let _ = child.kill();
                let _ = child.wait();
            })
    }
}

pub struct Hosts {
    job: Job,
    events: UnboundedSender<AppEvent>,
    by_device: HashMap<String, Host>,
    stopping: Vec<JoinHandle<()>>,
    crashes: HashMap<String, Vec<Instant>>,
    /// Devices whose host crashed too often, with what it ran then.
    given_up: HashMap<String, Request>,
    /// The device people hear themselves on.
    monitored: Option<String>,
    generations: u64,
}

impl Hosts {
    pub fn new(events: UnboundedSender<AppEvent>) -> io::Result<Hosts> {
        Ok(Hosts {
            job: Job::new()?,
            events,
            by_device: HashMap::new(),
            stopping: Vec::new(),
            crashes: HashMap::new(),
            given_up: HashMap::new(),
            monitored: None,
            generations: 0,
        })
    }

    pub fn set_monitored(&mut self, device: Option<String>) {
        self.monitored = device;
    }

    pub fn is_monitored(&self, device: &str) -> bool {
        self.monitored.as_deref() == Some(device)
    }

    /// Starts, updates and stops hosts until they match the settings.
    pub fn sync<'a>(
        &mut self,
        devices: impl Iterator<Item = (&'a String, &'a DeviceSettings)>,
        shown: &Shown,
    ) -> io::Result<()> {
        let mut needed = HashSet::new();
        let mut result = Ok(());
        for (device, settings) in devices {
            let Some(request) = self.wanted(device, settings, shown) else {
                continue;
            };
            needed.insert(device.clone());
            if self.given_up.get(device) == Some(&request) {
                continue;
            }
            self.given_up.remove(device);
            if let Err(error) = self.run(device, request) {
                result = Err(error);
            }
        }
        let unneeded = self
            .by_device
            .extract_if(|device, _| !needed.contains(device));
        let unneeded: Vec<Host> = unneeded.map(|(_, host)| host).collect();
        result.and(self.stop(unneeded))
    }

    fn stop(&mut self, hosts: Vec<Host>) -> io::Result<()> {
        self.stopping.retain(|thread| !thread.is_finished());
        for host in hosts {
            self.stopping.push(host.stop()?);
        }
        Ok(())
    }

    /// Stops all hosts and waits until they have saved. For the end of the app, which takes
    /// whatever still runs with it.
    pub fn stop_all(&mut self) {
        let hosts = self.by_device.drain().map(|(_, host)| host).collect();
        let _ = self.stop(hosts);
        for thread in self.stopping.drain(..) {
            let _ = thread.join();
        }
    }

    fn wanted(&self, device: &str, settings: &DeviceSettings, shown: &Shown) -> Option<Request> {
        if cfg!(feature = "demo") {
            return None;
        }
        let chain = &settings.chain.shown_only(shown);
        let is_microphone = settings.flow == Flow::Recording;
        let feeds_virtual_mic = chain.route.to_virtual_mic && settings.flow == Flow::Recording;
        let has_plugins = chain.plugins.iter().any(|plugin| plugin.enabled);
        let is_monitored = self.is_monitored(device);
        // People can listen to a device that is off too, and then hear it as it is.
        let (plugins, route) = if chain.enabled {
            (chain.plugins.clone(), chain.route.clone())
        } else {
            (Vec::new(), Route::default())
        };
        let board = &chain.soundboard;
        let has_soundboard = chain.enabled && board.is_on() && is_microphone;
        let soundboard = has_soundboard.then(|| SoundboardSettings {
            gain: board.gain(),
            listen: board.listen,
        });
        let has_apps = chain.enabled && chain.app_audio.is_on() && is_microphone;
        let apps = (chain.app_audio.apps.iter())
            .filter(|_| has_apps)
            .take(AppAudio::MOST)
            .map(|app| AppSettings {
                exe: app.exe.clone(),
                gain: app.gain(),
            })
            .collect();
        let has_work =
            chain.enabled && (feeds_virtual_mic || has_plugins) || has_soundboard || has_apps;
        (has_work || is_monitored).then(|| Request::Run {
            device: device.to_owned(),
            flow: settings.flow,
            plugins,
            route,
            monitor: is_monitored,
            soundboard,
            apps,
        })
    }

    fn run(&mut self, device: &str, request: Request) -> io::Result<()> {
        if let Some(host) = self.by_device.get_mut(device) {
            if host.running == request {
                return Ok(());
            }
            if write_line(&mut host.requests, &request).is_ok() {
                host.running = request;
                return Ok(());
            }
            let broken = self.by_device.remove(device);
            self.stop(broken.into_iter().collect())?;
        }
        let host = self.start(device, request)?;
        self.by_device.insert(device.to_owned(), host);
        Ok(())
    }

    fn start(&mut self, device: &str, request: Request) -> io::Result<Host> {
        self.generations += 1;
        let generation = self.generations;
        let mut child = Command::new(host_program()?)
            .arg("host")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        self.job.add(&child)?;
        let mut requests = child.stdin.take().expect("stdin was asked for");
        let reports = child.stdout.take().expect("stdout was asked for");
        write_line(&mut requests, &request)?;
        let (events, device) = (self.events.clone(), device.to_owned());
        thread::Builder::new()
            .name("host reports".into())
            .spawn(move || {
                let mut reports = BufReader::new(reports);
                while let Some(report) = read_line(&mut reports) {
                    let event = AppEvent::HostReport {
                        device: device.clone(),
                        generation,
                        report,
                    };
                    if events.unbounded_send(event).is_err() {
                        return;
                    }
                }
                let _ = events.unbounded_send(AppEvent::HostEnded { device, generation });
            })?;
        Ok(Host {
            child,
            requests,
            generation,
            running: request,
            plugins: HashMap::new(),
            suspect: None,
            routing: None,
            sounds: HashMap::new(),
        })
    }

    pub fn send(&mut self, device: &str, request: &Request) {
        if let Some(host) = self.by_device.get_mut(device) {
            if matches!(request, Request::OpenEditor { .. }) {
                // Windows only lets the program in front hand that place on.
                // SAFETY: takes a process id by value.
                let _ = unsafe { AllowSetForegroundWindow(host.child.id()) };
            }
            let _ = write_line(&mut host.requests, request);
            let _ = host.requests.flush();
        }
    }

    fn current(&mut self, device: &str, generation: u64) -> Option<&mut Host> {
        let host = self.by_device.get_mut(device)?;
        (host.generation == generation).then_some(host)
    }

    pub fn reported(&mut self, device: &str, generation: u64, report: Report) {
        let Some(host) = self.current(device, generation) else {
            return;
        };
        match report {
            Report::PluginLoading { plugin } => {
                host.suspect = Some(plugin.clone());
                host.plugins.insert(plugin, PluginState::Loading);
            }
            Report::PluginReady {
                plugin,
                latency_frames,
                has_editor,
            } => {
                host.suspect = None;
                let state = PluginState::Ready {
                    latency_frames,
                    has_editor,
                };
                host.plugins.insert(plugin, state);
            }
            Report::PluginFailed { plugin, reason } => {
                host.suspect = None;
                host.plugins.insert(plugin, PluginState::Failed(reason));
            }
            Report::PluginCrashed { plugin } => host.suspect = Some(plugin),
            Report::EditorClosed { .. } => {}
            Report::Routing(routing) => host.routing = Some(routing),
            Report::SoundStarted { sound } => *host.sounds.entry(sound).or_default() += 1,
            Report::SoundEnded { sound } => {
                if let Some(count) = host.sounds.get_mut(&sound) {
                    *count = count.saturating_sub(1);
                }
            }
            Report::SoundFailed { .. } => {}
        }
    }

    /// Cleans up after a host that ended on its own. The inner value is the plugin that took it
    /// down, if that is known. `None` when the host had already been replaced or stopped.
    pub fn ended(&mut self, device: &str, generation: u64) -> Option<Option<String>> {
        self.current(device, generation)?;
        let mut host = self.by_device.remove(device)?;
        let now = Instant::now();
        let crashes = self.crashes.entry(device.to_owned()).or_default();
        crashes.retain(|at| now.duration_since(*at) < CRASH_WINDOW);
        crashes.push(now);
        if crashes.len() > MAX_CRASHES && host.suspect.is_none() {
            self.given_up
                .insert(device.to_owned(), host.running.clone());
        }
        Some(host.suspect.take())
    }

    pub fn may_restart(&self, device: &str) -> bool {
        !self.given_up.contains_key(device)
    }

    pub fn plugin_state(&self, device: &str, plugin: &str) -> Option<&PluginState> {
        self.by_device.get(device)?.plugins.get(plugin)
    }

    pub fn is_sound_playing(&self, device: &str, sound: &str) -> bool {
        let host = self.by_device.get(device);
        host.is_some_and(|host| host.sounds.get(sound).is_some_and(|count| *count > 0))
    }

    pub fn routing(&self, device: &str) -> Option<&Routing> {
        self.by_device.get(device)?.routing.as_ref()
    }
}

/// The host sits next to the app.
pub fn host_program() -> io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("purrametric-host.exe"))
}
