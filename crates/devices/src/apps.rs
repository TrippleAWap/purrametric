//! The programs whose sound [`crate::AppCapture`] can record: those with a window on the taskbar,
//! and those that play sound.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowTextLengthW,
    GetWindowThreadProcessId, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, PWSTR};

use crate::list::find;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    /// The program's file name in lower case, such as "spotify.exe". It stays the same when the
    /// program starts again.
    pub exe: String,
    /// What the program calls itself, such as "Spotify".
    pub name: String,
    pub is_playing: bool,
}

/// One process of a program, by how it was found.
struct Found {
    exe: String,
    path: String,
    has_window: bool,
    is_playing: bool,
}

/// Sorted by name, those that play sound first.
pub fn running_apps() -> Vec<RunningApp> {
    let mut apps = BTreeMap::<String, RunningApp>::new();
    for found in processes().into_values() {
        let app = apps.entry(found.exe.clone()).or_insert_with(|| RunningApp {
            name: description(&found.path).unwrap_or_else(|| stem(&found.exe)),
            exe: found.exe,
            is_playing: false,
        });
        app.is_playing |= found.is_playing;
    }
    let mut apps: Vec<_> = apps.into_values().collect();
    apps.sort_by_key(|app| (!app.is_playing, app.name.to_lowercase()));
    apps
}

/// The processes to record for a program: those with a window, which have started the others,
/// or else those that play. Recording a process includes the ones it started, so the others are
/// left out, or they would be heard twice.
pub fn process_ids_of(exe: &str) -> Vec<u32> {
    let processes = processes();
    let of_it = || processes.iter().filter(|(_, found)| found.exe == exe);
    let with_window: Vec<u32> = of_it()
        .filter(|(_, it)| it.has_window)
        .map(|(id, _)| *id)
        .collect();
    if !with_window.is_empty() {
        return with_window;
    }
    of_it()
        .filter(|(_, it)| it.is_playing)
        .map(|(id, _)| *id)
        .collect()
}

fn processes() -> BTreeMap<u32, Found> {
    let own = std::process::id();
    let windows = processes_with_windows();
    let playing = processes_that_play();
    let mut processes = BTreeMap::new();
    for id in windows
        .iter()
        .chain(&playing)
        .copied()
        .filter(|id| *id != own)
    {
        if processes.contains_key(&id) {
            continue;
        }
        let Some(path) = path_of(id) else {
            continue;
        };
        let exe = Path::new(&path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        if exe.starts_with("purrametric") {
            continue;
        }
        let found = Found {
            exe,
            path,
            has_window: windows.contains(&id),
            is_playing: playing.contains(&id),
        };
        processes.insert(id, found);
    }
    processes
}

fn processes_with_windows() -> BTreeSet<u32> {
    let mut found = BTreeSet::new();
    // SAFETY: the callback only runs during the call, while `found` lives.
    let _ = unsafe { EnumWindows(Some(add_window), LPARAM((&raw mut found) as isize)) };
    found
}

/// Takes the windows that the taskbar shows.
unsafe extern "system" fn add_window(window: HWND, found: LPARAM) -> BOOL {
    // SAFETY: `found` is the set handed to `EnumWindows`; the rest are plain calls on a window
    // that may be gone already, which they handle.
    unsafe {
        let found = &mut *(found.0 as *mut BTreeSet<u32>);
        let is_tool = GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        let has_owner = GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid());
        let mut cloaked = 0u32;
        let is_cloaked = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0;
        let is_shown = IsWindowVisible(window).as_bool() && GetWindowTextLengthW(window) > 0;
        if is_shown && !is_tool && !has_owner && !is_cloaked {
            let mut id = 0;
            GetWindowThreadProcessId(window, Some(&mut id));
            found.insert(id);
        }
    }
    BOOL(1)
}

/// On any output, since every program can choose its own.
fn processes_that_play() -> BTreeSet<u32> {
    let mut playing = BTreeSet::new();
    let outputs = crate::list().unwrap_or_default();
    for output in outputs.iter().filter(|it| it.flow == chain::Flow::Playback) {
        // SAFETY: COM calls on interfaces that live through them.
        let _ = unsafe {
            (|| -> windows::core::Result<()> {
                let manager: IAudioSessionManager2 =
                    find(&output.id)?.Activate(CLSCTX_ALL, None)?;
                let sessions = manager.GetSessionEnumerator()?;
                for index in 0..sessions.GetCount()? {
                    let session: IAudioSessionControl2 = sessions.GetSession(index)?.cast()?;
                    if session.GetState()? == AudioSessionStateActive {
                        playing.insert(session.GetProcessId().unwrap_or_default());
                    }
                }
                Ok(())
            })()
        };
    }
    playing.remove(&0);
    playing
}

fn path_of(process_id: u32) -> Option<String> {
    // SAFETY: plain calls, with a buffer that says how long it is. The handle is closed below.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id).ok()?;
        let mut path = [0u16; 1024];
        let mut length = path.len() as u32;
        let name = PWSTR(path.as_mut_ptr());
        let is_read = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, name, &mut length);
        let _ = CloseHandle(process);
        is_read.ok()?;
        Some(String::from_utf16_lossy(&path[..length as usize]))
    }
}

fn stem(exe: &str) -> String {
    let stem = Path::new(exe)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    let mut letters = stem.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// The "File description" that Explorer shows for a program.
fn description(path: &str) -> Option<String> {
    let path = HSTRING::from(path);
    // SAFETY: the buffer is as long as Windows said, and the texts found in it are read before it
    // goes away. Their lengths are counted in characters and include the null.
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 {
            return None;
        }
        let mut info = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, info.as_mut_ptr().cast()).ok()?;
        let (mut languages, mut length) = (std::ptr::null_mut(), 0u32);
        let query = HSTRING::from(r"\VarFileInfo\Translation");
        VerQueryValueW(
            info.as_ptr().cast(),
            PCWSTR(query.as_ptr()),
            &mut languages,
            &mut length,
        )
        .ok()
        .ok()?;
        if length < 4 {
            return None;
        }
        let [language, code_page] = *languages.cast::<[u16; 2]>();
        let query = HSTRING::from(format!(
            r"\StringFileInfo\{language:04x}{code_page:04x}\FileDescription"
        ));
        let (mut text, mut length) = (std::ptr::null_mut(), 0u32);
        VerQueryValueW(
            info.as_ptr().cast(),
            PCWSTR(query.as_ptr()),
            &mut text,
            &mut length,
        )
        .ok()
        .ok()?;
        let text = std::slice::from_raw_parts(text.cast::<u16>(), length as usize);
        let text = String::from_utf16_lossy(text.split(|it| *it == 0).next()?);
        let text = text.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_are_named() {
        assert_eq!(stem("spotify.exe"), "Spotify");
        let explorer = std::env::var("WINDIR").unwrap() + r"\explorer.exe";
        // In the language of this Windows.
        assert!(description(&explorer).is_some_and(|name| !name.is_empty()));
        assert_eq!(description(r"C:\nothing\here.exe"), None);
    }
}
