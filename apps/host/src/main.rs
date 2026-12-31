//! Everything the window hands to another process: plugins, which may crash, virtual microphones,
//! and changes to Windows that need an administrator.

#![windows_subsystem = "windows"]

mod admin;
mod app_audio;
mod blame;
mod board;
mod host;
mod pipe;
mod process;
mod rack;
mod route;
mod scan;
mod serve;

use std::process::ExitCode;

use link::Scope;

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let command = arguments.next().unwrap_or_default();
    let result = match command.to_string_lossy().as_ref() {
        "host" => host::run(match arguments.next() {
            Some(argument) if argument == "--session" => Scope::Session,
            _ => Scope::System,
        }),
        "scan" => scan::run(arguments),
        "probe" => scan::probe(arguments),
        "admin" => std::process::exit(admin::run(arguments) as i32),
        _ => Err(anyhow::anyhow!(
            "This program belongs to Purrametric and isn't started by hand."
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("{problem:#}");
            ExitCode::FAILURE
        }
    }
}
