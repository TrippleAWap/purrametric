//! The part that runs with administrator rights.

use std::ffi::OsString;
use std::path::Path;

use setup::Failure;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::core::Error;

/// Returns the code to exit with, which is 0 when all is done.
pub fn run(arguments: impl Iterator<Item = OsString>) -> u32 {
    if let Ok(program) = std::env::current_exe() {
        setup::log_to(&program.with_file_name("setup.log"));
    }
    let arguments: Vec<String> = arguments
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    match perform(&arguments) {
        Ok(()) => 0,
        Err(failure) => {
            setup::note(&format!("failed: {failure}"));
            failure.code()
        }
    }
}

fn perform(arguments: &[String]) -> Result<(), Failure> {
    let (task, rest) = (arguments.split_first()).ok_or(Error::from(E_INVALIDARG))?;
    match (task.as_str(), rest) {
        ("install", [name, dll]) if name == "--apo" => setup::install(Path::new(dll)),
        ("uninstall", []) => setup::uninstall(),
        ("attach", device_ids) => setup::attach(device_ids),
        ("detach", device_ids) => setup::detach(device_ids),
        ("repair", []) => setup::repair(),
        ("restart-audio", []) => {
            let program = std::env::current_exe().map_err(Error::from)?;
            setup::restart_audio(program.parent().unwrap_or(&program))
        }
        _ => Err(Error::from(E_INVALIDARG).into()),
    }
}
