//! Puts the audio part into Windows, attaches it to devices, and takes all of it out again.

mod check;
mod elevate;
mod endpoint;
mod engine;
mod log;
mod register;
mod registry;
mod restart;
mod slots;
#[cfg(test)]
mod tests;

use std::fmt;
use std::path::Path;

use windows::core::{Error, HRESULT};

use crate::endpoint::{DeviceId, Endpoint, OWN_KEY, Record};

pub use crate::elevate::run_elevated;
pub use crate::log::{log_to, note};

/// How a device's sound is handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Detached,
    Attached,
    /// Windows or another program changed what was set up, so nothing is processed.
    Damaged,
}

/// Something only an administrator may do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Task {
    Attach(Vec<String>),
    Detach(Vec<String>),
    /// Puts back whatever got lost on devices that should be attached.
    Repair,
    /// Has Windows run the audio part of this version, and no longer the one from before.
    RestartAudio,
    /// Detaches everything and removes the audio part from Windows.
    Uninstall,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The user said no to Windows' question.
    Refused,
    Failed(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Problem::Refused => write!(f, "Windows needs your permission for this."),
            Problem::Failed(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for Problem {}

/// Why a task wasn't done. Goes from the helper to the app as the code it exits with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    NotInstalled,
    NoSuchDevice,
    /// Windows starts no effects of ours for this device, wherever they are put.
    NotAccepted,
    NeedsRestart,
    Windows(Error),
}

/// Marks codes as not from Microsoft.
const OWN_CODES: u32 = 0xA000_0000;

impl Failure {
    const OWN: [Failure; 4] = [
        Failure::NotInstalled,
        Failure::NoSuchDevice,
        Failure::NotAccepted,
        Failure::NeedsRestart,
    ];

    pub fn code(&self) -> u32 {
        match (Failure::OWN.iter().position(|own| own == self), self) {
            (Some(index), _) => OWN_CODES + index as u32,
            (None, Failure::Windows(problem)) => problem.code().0 as u32,
            (None, _) => OWN_CODES,
        }
    }

    pub(crate) fn from_code(code: u32) -> Failure {
        let own = code.checked_sub(OWN_CODES);
        own.and_then(|index| Failure::OWN.get(index as usize).cloned())
            .unwrap_or_else(|| Failure::Windows(HRESULT(code as i32).into()))
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::NotInstalled => write!(
                f,
                "Purrametric isn't installed completely. Run its installer again."
            ),
            Failure::NoSuchDevice => write!(f, "Windows doesn't know this device any more."),
            Failure::NotAccepted => {
                write!(f, "Windows lets no effects change this device's sound.")
            }
            Failure::NeedsRestart => write!(f, "It will work after the PC has restarted."),
            Failure::Windows(problem) => write!(f, "{problem}"),
        }
    }
}

impl std::error::Error for Failure {}

impl From<Error> for Failure {
    fn from(problem: Error) -> Failure {
        Failure::Windows(problem)
    }
}

/// Looks into the registry, which needs no special rights.
pub fn state(device_id: &str) -> State {
    let endpoint = DeviceId::parse(device_id).and_then(|id| Endpoint::load(&id).ok()?);
    let Some(endpoint) = endpoint else {
        return State::Detached;
    };
    if slots::is_in_place(&endpoint.found) && register::is_complete() {
        State::Attached
    } else if slots::mentions_us(&endpoint.found.effects)
        || matches!(Record::load(&endpoint.id), Ok(Some(_)))
        || matches!(former_id(&endpoint), Ok(Some(_)))
    {
        State::Damaged
    } else {
        State::Detached
    }
}

/// The id a device was attached under before Windows gave it a new one.
fn former_id(endpoint: &Endpoint) -> Result<Option<DeviceId>, Error> {
    let Some(lasting_id) = endpoint.lasting_id() else {
        return Ok(None);
    };
    for id in Record::devices()? {
        let is_same = id.flow == endpoint.id.flow
            && id != endpoint.id
            && Record::load(&id)?.and_then(|it| it.lasting_id).as_ref() == Some(&lasting_id);
        if is_same && Endpoint::load(&id)?.is_none() {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

// What follows needs administrator rights.

/// Makes the audio part known to Windows, and puts back what got lost on devices it was attached
/// to before.
pub fn install(dll: &Path) -> Result<(), Failure> {
    note(&format!("install {}", dll.display()));
    if !dll.is_absolute() || !dll.is_file() {
        return Err(Failure::NotInstalled);
    }
    register::register(dll)?;
    repair()
}

pub fn uninstall() -> Result<(), Failure> {
    note("uninstall");
    let mut result = Ok(());
    for id in DeviceId::all()? {
        match restore(&id) {
            // Without a restart the sound goes on through what is already loaded.
            Ok(true) => _ = restart(&id),
            Ok(false) => {}
            Err(problem) => result = result.and(Err(problem)),
        }
    }
    // Windows drops all effects of a device that names one it doesn't know, so not before that.
    result?;
    register::unregister()?;
    registry::delete_tree(OWN_KEY)?;
    Ok(())
}

/// Has the sound of these devices pass through the audio part.
pub fn attach(device_ids: &[String]) -> Result<(), Failure> {
    each(device_ids, attach_one)
}

/// Leaves these devices as they were before.
pub fn detach(device_ids: &[String]) -> Result<(), Failure> {
    each(device_ids, |id| {
        if restore(id)? {
            restart(id)?;
        }
        Ok(())
    })
}

pub fn repair() -> Result<(), Failure> {
    note("repair");
    let mut result = Ok(());
    for id in DeviceId::all()? {
        if state(&id.full()) != State::Damaged {
            continue;
        }
        let repaired = attach_one(&id);
        if repaired.is_ok()
            && let Some(endpoint) = Endpoint::load(&id)?
            && let Some(former) = former_id(&endpoint)?
        {
            Record::delete(&former)?;
        }
        result = result.and(repaired);
    }
    result
}

/// Has Windows run the audio part that belongs to the programs in this folder.
pub fn restart_audio(programs: &Path) -> Result<(), Failure> {
    note("restart audio");
    let version = env!("CARGO_PKG_VERSION");
    let dll = programs.join(format!(r"apo\{version}\purrametric_apo.dll"));
    if dll.is_file() && register::installed_dll().as_ref() != Some(&dll) {
        register::register(&dll)?;
    }
    engine::restart()
}

/// Does as much as possible and returns the first problem.
fn each(ids: &[String], work: fn(&DeviceId) -> Result<(), Failure>) -> Result<(), Failure> {
    let results = ids.iter().map(|id| {
        let id = DeviceId::parse(id).ok_or(Failure::NoSuchDevice)?;
        work(&id)
    });
    results.fold(Ok(()), Result::and)
}

fn attach_one(id: &DeviceId) -> Result<(), Failure> {
    note(&format!("attach {}", id.full()));
    if !register::is_complete() {
        return Err(Failure::NotInstalled);
    }
    let mut endpoint = Endpoint::load(id)?.ok_or(Failure::NoSuchDevice)?;
    if slots::is_in_place(&endpoint.found) {
        return Ok(());
    }
    endpoint.restore()?;
    endpoint.forgive_failures()?;
    for position in slots::candidates(&endpoint.found) {
        let is_registered = |class: &str| endpoint.is_registered(class);
        let changes = slots::plan(&endpoint.found, position, &is_registered);
        if let Err(problem) = endpoint.change(changes) {
            let _ = endpoint.restore();
            return Err(problem.into());
        }
        let watch = check::Watch::start(id);
        if !restart(id)? {
            return Ok(());
        }
        let has_started = watch.has_started();
        note(&format!("{position:?}: has started = {has_started}"));
        if has_started {
            return Ok(());
        }
        endpoint.restore()?;
    }
    restart(id)?;
    Err(Failure::NotAccepted)
}

/// False when there was nothing to put back.
fn restore(id: &DeviceId) -> Result<bool, Failure> {
    let Some(mut endpoint) = Endpoint::load(id)? else {
        Record::delete(id)?;
        return Ok(false);
    };
    let was_changed = endpoint.restore()?;
    if was_changed {
        note(&format!("restored {}", id.full()));
    }
    Ok(was_changed)
}

/// False when the device isn't plugged in. It reads its effects when it comes back.
fn restart(id: &DeviceId) -> Result<bool, Failure> {
    let _com = devices::Com::start();
    if !devices::is_active(&id.full()) {
        return Ok(false);
    }
    let restarted = restart::restart(id);
    note(&format!("restart {}: {restarted:?}", id.guid));
    if restarted? {
        Ok(true)
    } else {
        Err(Failure::NeedsRestart)
    }
}
