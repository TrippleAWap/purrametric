//! What buttons do when it takes more than changing a setting.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::path::{Path, PathBuf};

use chain::message::FoundPlugin;
use chain::{Flow, Plugin};
use devices::Device;
use futures::channel::oneshot;
use gpui::{prelude::*, *};
use import::export::{self, Format};
use setup::{Problem, State, Task as SetupTask};

use crate::library::Library;
use crate::studio::{SetupWork, Studio};
use crate::updates::Updates;

/// Starts or stops processing the selected device's sound. The first time, Windows has to be
/// asked to let the audio part in.
pub fn turn_device(studio: &Entity<Studio>, is_on: bool, cx: &mut App) {
    let Some(device) = studio.read(cx).selected().cloned() else {
        return;
    };
    let route = &studio.read(cx).chain().route;
    let is_routed = route.to_virtual_mic && device.flow == Flow::Recording;
    if !is_on {
        studio.update(cx, |studio, cx| {
            studio.edit(cx, |chain| chain.enabled = false);
        });
    } else if is_routed || studio.read(cx).setup_state(&device.id) == State::Attached {
        studio.update(cx, |studio, cx| studio.turn_on(&device, cx));
    } else {
        set_up_device(studio, device, cx);
    }
}

/// Attaches a device, or repairs it if it was attached before, and turns it on.
pub fn set_up_device(studio: &Entity<Studio>, device: Device, cx: &mut App) {
    if studio.read(cx).being_set_up.is_some() {
        return;
    }
    let (work, task) = match studio.read(cx).setup_state(&device.id) {
        State::Damaged => (SetupWork::Repair, SetupTask::Repair),
        _ => (
            SetupWork::Attach,
            SetupTask::Attach(vec![device.id.clone()]),
        ),
    };
    studio.update(cx, |studio, _| studio.prepare_device(&device.id));
    work_on(studio, device, work, task, cx);
}

/// Restarts Windows' sound, so that it runs the audio part of this version.
pub fn restart_audio(studio: &Entity<Studio>, device: Device, cx: &mut App) {
    if studio.read(cx).being_set_up.is_none() {
        work_on(
            studio,
            device,
            SetupWork::RestartAudio,
            SetupTask::RestartAudio,
            cx,
        );
    }
}

fn work_on(
    studio: &Entity<Studio>,
    device: Device,
    work: SetupWork,
    task: SetupTask,
    cx: &mut App,
) {
    studio.update(cx, |studio, cx| {
        studio.being_set_up = Some((device.id.clone(), work));
        cx.notify();
    });
    run_setup(studio, task, cx, move |studio, result, cx| {
        studio.update(cx, |studio, cx| {
            studio.being_set_up = None;
            match (result, work) {
                (Ok(()), SetupWork::Attach) => studio.turn_on(&device, cx),
                (Ok(()), SetupWork::Repair) => {
                    studio.turn_on(&device, cx);
                    studio.tell("Repaired. The sound goes through Purrametric again.");
                }
                (Ok(()), SetupWork::RestartAudio) => studio.audio_restarted(),
                (Err(Problem::Refused), _) => {
                    studio.tell("Windows didn't get your permission, so nothing changed.");
                }
                (Err(Problem::Failed(reason)), SetupWork::RestartAudio) => {
                    studio.warn(format!("Windows' sound couldn't be restarted. {reason}"));
                    studio.show_window();
                }
                (Err(Problem::Failed(reason)), _) => {
                    studio.warn(format!("{} couldn't be set up. {reason}", device.name));
                    studio.show_window();
                }
            }
            cx.notify();
        });
    });
}

/// Does a setup task without holding up the window.
pub fn run_setup(
    studio: &Entity<Studio>,
    task: SetupTask,
    cx: &mut App,
    done: impl FnOnce(Entity<Studio>, Result<(), Problem>, &mut App) + 'static,
) {
    let studio = studio.clone();
    #[cfg(not(feature = "demo"))]
    let run = setup::run_elevated;
    #[cfg(feature = "demo")]
    let run = crate::demo::run_setup;
    let work = (cx.background_executor()).spawn(async move { run(&task) });
    cx.spawn(async move |cx| {
        let result = work.await;
        cx.update(|cx| {
            studio.read(cx).look_again();
            done(studio, result, cx);
        });
    })
    .detach();
}

/// False when there is no virtual cable to send the sound to.
pub fn use_virtual_mic(studio: &Entity<Studio>, is_on: bool, cx: &mut App) -> bool {
    let has_cable = (studio.read(cx).selected())
        .is_some_and(|device| studio.read(cx).cable_for(&device.id).is_some());
    if is_on && !has_cable {
        return false;
    }
    studio.update(cx, |studio, cx| {
        studio.edit(cx, |chain| {
            chain.route.to_virtual_mic = is_on;
            chain.enabled |= is_on;
        });
    });
    true
}

/// What apps call the microphone the sound is sent to.
pub fn virtual_mic_name(studio: &Studio) -> Option<String> {
    let cable = studio.cable_for(&studio.selected()?.id)?;
    Some(cable.microphone_name.clone())
}

pub fn add_plugin(studio: &Entity<Studio>, found: FoundPlugin, cx: &mut App) {
    let plugin = Plugin {
        id: new_id(),
        name: found.name,
        vendor: found.vendor,
        format: found.format,
        path: found.path,
        class_id: found.class_id,
        enabled: true,
    };
    studio.update(cx, |studio, cx| studio.add_plugin(plugin, cx));
}

/// Random, so a new copy of a plugin never picks up the settings of one that was removed.
pub fn new_id() -> String {
    format!("{:016x}", RandomState::new().build_hasher().finish())
}

pub fn add_plugin_folder(studio: &Entity<Studio>, library: &Entity<Library>, cx: &mut App) {
    let options = PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: None,
    };
    let (studio, library) = (studio.clone(), library.clone());
    let answer = cx.prompt_for_paths(options);
    ask(answer, cx, move |folders, cx| {
        studio.update(cx, |studio, cx| {
            studio.change_settings(cx, |settings| {
                for folder in folders {
                    if !settings.plugin_folders.contains(&folder) {
                        settings.plugin_folders.push(folder);
                    }
                }
            });
        });
        library.update(cx, |library, cx| library.refresh(true, cx));
    });
}

pub fn add_sounds(studio: &Entity<Studio>, cx: &mut App) {
    let options = PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: None,
    };
    let studio = studio.clone();
    let answer = cx.prompt_for_paths(options);
    ask(answer, cx, move |files, cx| {
        studio.update(cx, |studio, cx| studio.add_sounds(&files, cx));
    });
}

pub fn import_presets(studio: &Entity<Studio>, cx: &mut App) {
    let options = PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: None,
    };
    let studio = studio.clone();
    let answer = cx.prompt_for_paths(options);
    ask(answer, cx, move |files, cx| {
        studio.update(cx, |studio, cx| import_files(studio, &files, cx));
    });
}

pub fn import_files(studio: &mut Studio, files: &[PathBuf], cx: &mut Context<Studio>) {
    let mut names = Vec::new();
    for file in files {
        let shown = file.file_name().unwrap_or_default().to_string_lossy();
        match import::read(file) {
            Ok(imported) => {
                if !imported.left_out.is_empty() {
                    let left_out = imported.left_out.join(", ");
                    studio.warn(format!("“{shown}” was imported without: {left_out}"));
                }
                for mut preset in imported.presets {
                    preset.name = studio.free_name(&preset);
                    names.push(preset.name.clone());
                    studio.add_preset(preset, cx);
                }
            }
            Err(reason) => studio.warn(format!("“{shown}” couldn't be imported. {reason}")),
        }
    }
    match names.as_slice() {
        [] => {}
        [name] => {
            studio.tell(format!("Imported “{name}”."));
            studio.apply_preset(name, cx);
        }
        _ => studio.tell(format!("Imported {} presets.", names.len())),
    }
    cx.notify();
}

/// Lets the user save the selected device's EQ as a file for others.
pub fn export_preset(studio: &Entity<Studio>, format: Format, cx: &mut App) {
    let preset = studio.read(cx).sound_as_preset();
    let name = (preset.name).replace(['<', '>', ':', '"', '/', '\\', '|', '?', '*'], "_");
    let name = format!("{name}.{}", format.extension());
    // Without a folder, Windows opens the one that was used last.
    let answer = cx.prompt_for_new_path(Path::new(""), Some(&name));
    let studio = studio.clone();
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(mut path))) = answer.await else {
            return;
        };
        if path.extension().is_none() {
            path.set_extension(format.extension());
        }
        let result = export::write(&path, &preset, format);
        let shown = path.file_name().unwrap_or_default().to_string_lossy();
        cx.update(|cx| {
            studio.update(cx, |studio, cx| {
                match result {
                    Ok(()) => studio.tell(format!("Saved “{shown}”.")),
                    Err(error) => studio.warn(format!("“{shown}” couldn't be saved: {error}")),
                }
                cx.notify();
            });
        });
    })
    .detach();
}

fn ask(
    answer: oneshot::Receiver<anyhow::Result<Option<Vec<PathBuf>>>>,
    cx: &mut App,
    chosen: impl FnOnce(Vec<PathBuf>, &mut App) + 'static,
) {
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = answer.await {
            cx.update(|cx| chosen(paths, cx));
        }
    })
    .detach();
}

/// Shows up in the title bar once there is a new version, and after an update.
pub fn update_button(cx: &App) -> Option<AnyElement> {
    Some(Updates::of(cx).into_any_element())
}
