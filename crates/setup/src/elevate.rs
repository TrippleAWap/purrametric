//! Runs tasks that only an administrator may do, in a process of their own.

use std::io;

use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, w};

use crate::{Failure, Problem, Task};

const HELPER: &str = "purrametric-host.exe";

/// Asks for permission, does the task in a process with administrator rights, and waits for it.
pub fn run_elevated(task: &Task) -> Result<(), Problem> {
    let failed = |problem: io::Error| Problem::Failed(problem.to_string());
    let helper = std::env::current_exe()
        .map_err(failed)?
        .with_file_name(HELPER);
    let _com = devices::Com::start();
    match run(
        &HSTRING::from(helper.as_path()),
        &HSTRING::from(arguments(task)),
    ) {
        Ok(0) => Ok(()),
        Ok(code) => Err(Problem::Failed(Failure::from_code(code).to_string())),
        Err(problem) if problem.code() == ERROR_CANCELLED.to_hresult() => Err(Problem::Refused),
        Err(problem) => Err(Problem::Failed(problem.message())),
    }
}

fn arguments(task: &Task) -> String {
    match task {
        Task::Attach(devices) => format!("admin attach {}", devices.join(" ")),
        Task::Detach(devices) => format!("admin detach {}", devices.join(" ")),
        Task::Repair => "admin repair".to_owned(),
        Task::RestartAudio => "admin restart-audio".to_owned(),
        Task::Uninstall => "admin uninstall".to_owned(),
    }
}

fn run(program: &HSTRING, arguments: &HSTRING) -> windows::core::Result<u32> {
    let mut request = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(program.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: the texts live through the call, and the process is closed once, after its end.
    unsafe {
        ShellExecuteExW(&mut request)?;
        let process: HANDLE = request.hProcess;
        WaitForSingleObject(process, INFINITE);
        let mut code = 0;
        let result = GetExitCodeProcess(process, &mut code);
        let _ = CloseHandle(process);
        result.map(|()| code)
    }
}
