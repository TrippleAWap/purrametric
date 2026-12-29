#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod app;
mod assets;
mod autostart;
#[cfg(feature = "demo")]
mod demo;
mod hosts;
mod job;
mod library;
mod monitor;
#[cfg(not(feature = "demo"))]
mod neighbours;
mod screen;
mod shortcuts;
mod studio;
mod theme;
mod tray;
mod ui;
mod updates;
mod win;

use anyhow::Result;
use gpui::QuitMode;

use crate::app::Start;
use crate::win::OnlyInstance;

fn main() -> Result<()> {
    #[cfg(feature = "demo")]
    demo::use_own_folders();
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let has = |name: &str| arguments.iter().any(|argument| argument == name);
    if has("--start-with-windows") {
        return Ok(autostart::set(true)?);
    }
    let update_problem = arguments
        .iter()
        .skip_while(|argument| *argument != "--update-problem")
        .nth(1)
        .cloned();
    let start = Start {
        in_tray: has("--tray"),
        update_problem,
    };
    let Some(instance) = OnlyInstance::claim()? else {
        return Ok(());
    };
    gpui_platform::application()
        .with_assets(assets::Assets)
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            if let Err(problem) = app::start(start, instance, cx) {
                eprintln!("Purrametric couldn't start: {problem:#}");
                cx.quit();
            }
        });
    Ok(())
}
