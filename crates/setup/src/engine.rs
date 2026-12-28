//! Restarts Windows' audio engine, which keeps the DLL it loaded first for as long as it runs.

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    CloseHandle, ERROR_MORE_DATA, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_NOT_ACTIVE, HANDLE,
};
use windows::Win32::Security::SE_DEBUG_NAME;
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, ENUM_SERVICE_STATUSW, EnumDependentServicesW,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE, SC_MANAGER_CONNECT,
    SERVICE_ACTIVE, SERVICE_CONTROL_STOP, SERVICE_ENUMERATE_DEPENDENTS, SERVICE_QUERY_STATUS,
    SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STOP, SERVICE_STOPPED,
    StartServiceW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};
use windows::core::{Error, HSTRING, Result};

use crate::registry::enable_privilege;
use crate::{Failure, note};

const SERVICE: &str = "Audiosrv";
const ENGINE: &str = "audiodg.exe";
const PATIENCE_WITH_SERVICE: Duration = Duration::from_secs(10);
const PATIENCE_WITH_ENGINE_MS: u32 = 3000;

/// Interrupts all sound of the PC for a few seconds.
pub fn restart() -> std::result::Result<(), Failure> {
    // Without it, the engine can only be left to end by itself.
    let _ = enable_privilege(SE_DEBUG_NAME);
    let manager = ServiceHandle::manager()?;
    let service = manager.service(SERVICE)?;
    let engines: Vec<Process> = find_processes(ENGINE)?
        .into_iter()
        .filter_map(|id| Process::open(id).ok())
        .collect();

    let dependents = service.running_dependents()?;
    let stopped = (dependents.iter())
        .try_for_each(|name| manager.service(name)?.stop())
        .and_then(|()| service.stop());
    let have_ended = stopped.is_ok() && engines.iter().all(Process::end);
    // Whatever went wrong before this, the PC must not stay silent.
    let started = service.start();
    for name in &dependents {
        let _ = manager.service(name).and_then(|it| it.start());
    }
    note(&format!(
        "restart audio: stopped {stopped:?}, engine ended = {have_ended}, started {started:?}"
    ));
    stopped?;
    started?;
    if have_ended {
        Ok(())
    } else {
        Err(Failure::NeedsRestart)
    }
}

struct ServiceHandle(SC_HANDLE);

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed once.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

impl ServiceHandle {
    fn manager() -> Result<ServiceHandle> {
        // SAFETY: a plain call for this PC's own services.
        unsafe { OpenSCManagerW(None, None, SC_MANAGER_CONNECT) }.map(ServiceHandle)
    }

    fn service(&self, name: &str) -> Result<ServiceHandle> {
        let rights =
            SERVICE_STOP | SERVICE_START | SERVICE_QUERY_STATUS | SERVICE_ENUMERATE_DEPENDENTS;
        // SAFETY: the name is valid for the call.
        unsafe { OpenServiceW(self.0, &HSTRING::from(name), rights) }.map(ServiceHandle)
    }

    fn running_dependents(&self) -> Result<Vec<String>> {
        let (mut bytes, mut count) = (0, 0);
        // SAFETY: valid pointers; without a buffer it only tells the size.
        let sized = unsafe {
            EnumDependentServicesW(self.0, SERVICE_ACTIVE, None, 0, &mut bytes, &mut count)
        };
        match sized {
            Ok(()) => return Ok(Vec::new()),
            Err(problem) if problem.code() == ERROR_MORE_DATA.to_hresult() => {}
            Err(problem) => return Err(problem),
        }
        let length = (bytes as usize).div_ceil(size_of::<ENUM_SERVICE_STATUSW>());
        let mut services = vec![ENUM_SERVICE_STATUSW::default(); length];
        // SAFETY: the buffer is as large as asked for, and the names point into it.
        unsafe {
            EnumDependentServicesW(
                self.0,
                SERVICE_ACTIVE,
                Some(services.as_mut_ptr()),
                bytes,
                &mut bytes,
                &mut count,
            )?;
            let names = services.iter().take(count as usize);
            Ok(names
                .map(|service| service.lpServiceName.to_string().unwrap_or_default())
                .collect())
        }
    }

    fn state(&self) -> Result<SERVICE_STATUS_CURRENT_STATE> {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: valid pointers.
        unsafe { QueryServiceStatus(self.0, &mut status)? };
        Ok(status.dwCurrentState)
    }

    fn stop(&self) -> Result<()> {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: valid pointers.
        let asked = unsafe { ControlService(self.0, SERVICE_CONTROL_STOP, &mut status) };
        ignore(asked, ERROR_SERVICE_NOT_ACTIVE.to_hresult())?;
        let deadline = Instant::now() + PATIENCE_WITH_SERVICE;
        while self.state()? != SERVICE_STOPPED {
            if Instant::now() > deadline {
                return Err(windows::Win32::Foundation::ERROR_SERVICE_REQUEST_TIMEOUT.into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    fn start(&self) -> Result<()> {
        // SAFETY: a plain call without arguments for the service.
        let started = unsafe { StartServiceW(self.0, None) };
        ignore(started, ERROR_SERVICE_ALREADY_RUNNING.to_hresult())
    }
}

fn ignore(result: Result<()>, harmless: windows::core::HRESULT) -> Result<()> {
    result.or_else(|problem| (problem.code() == harmless).then_some(()).ok_or(problem))
}

/// Held open, so its id can't pass to another process in the meantime.
struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: the handle is owned and closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Process {
    fn open(id: u32) -> Result<Process> {
        // SAFETY: a plain call.
        unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, id) }.map(Process)
    }

    /// Lets it end by itself first. False when it is still there afterwards.
    fn end(&self) -> bool {
        self.wait() || {
            // SAFETY: the handle is valid and may end the process.
            let _ = unsafe { TerminateProcess(self.0, 1) };
            self.wait()
        }
    }

    fn wait(&self) -> bool {
        // SAFETY: the handle is valid and may be waited for.
        let result = unsafe { WaitForSingleObject(self.0, PATIENCE_WITH_ENGINE_MS) };
        result == windows::Win32::Foundation::WAIT_OBJECT_0
    }
}

fn find_processes(name: &str) -> Result<Vec<u32>> {
    let mut list: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: Windows fills in a list of `count` entries, whose names live as long as the list,
    // and it is freed once.
    unsafe {
        WTSEnumerateProcessesW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut list, &mut count)?;
        if list.is_null() {
            return Err(Error::from_thread());
        }
        let ids = std::slice::from_raw_parts(list, count as usize)
            .iter()
            .filter(|process| {
                let its_name = process.pProcessName;
                !its_name.is_null()
                    && (its_name.to_string()).is_ok_and(|it| it.eq_ignore_ascii_case(name))
            })
            .map(|process| process.ProcessId)
            .collect();
        WTSFreeMemory(list as *mut c_void);
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn processes_are_found_by_name() {
        let program = std::env::current_exe().unwrap();
        let name = program.file_name().unwrap().to_string_lossy();
        assert!(find_processes(&name).unwrap().contains(&std::process::id()));
        assert!(find_processes("no such program.exe").unwrap().is_empty());
    }

    #[test]
    fn a_process_that_does_not_end_by_itself_is_ended() {
        let mut child = std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let has_ended = Process::open(child.id()).unwrap().end();
        let _ = child.kill();
        let _ = child.wait();
        assert!(has_ended);
    }
}
