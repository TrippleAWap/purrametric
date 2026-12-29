//! Keys that play sounds while another program is in front, such as a game. Any keys held together
//! make a shortcut, as many as the keyboard can tell apart.

use std::cell::RefCell;
use std::io;
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};

use futures::channel::mpsc::UnboundedSender;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyNameTextW, MAPVK_VK_TO_VSC, MapVirtualKeyW, VIRTUAL_KEY, VK_CONTROL,
    VK_ESCAPE, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::app::AppEvent;

/// What the keyboard is watched for. Shared with the thread that watches it, which only holds the
/// lock for a moment, since the keyboard of the whole PC waits for it.
#[derive(Default)]
pub struct Watched {
    /// Each one in the order of [`in_order`].
    pub shortcuts: Vec<Vec<u16>>,
    /// Tells every key that goes down while this is on, instead of looking for shortcuts.
    pub is_recording: bool,
}

/// Runs until it is dropped.
pub struct Shortcuts {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Shortcuts {
    pub fn start(
        events: UnboundedSender<AppEvent>,
        watched: Arc<Mutex<Watched>>,
    ) -> io::Result<Shortcuts> {
        let (send, started) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("shortcuts".into())
            .spawn(move || {
                let mut message = MSG::default();
                // SAFETY: a place for a message. This makes Windows create the thread's queue, so
                // that `drop` can always reach it.
                let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
                WATCH.set(Some(Watch {
                    events,
                    watched,
                    held: Vec::new(),
                }));
                // SAFETY: the procedure is a plain function, and Windows calls it on this thread
                // while it waits for messages below.
                let hook = unsafe {
                    let module = GetModuleHandleW(None).unwrap_or_default();
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), Some(module.into()), 0)
                };
                // SAFETY: plain call.
                let id = unsafe { GetCurrentThreadId() };
                let hook = match hook {
                    Ok(hook) => hook,
                    Err(error) => {
                        let _ = send.send(Err(io::Error::other(error)));
                        return;
                    }
                };
                let _ = send.send(Ok(id));
                // SAFETY: a place for the message. It returns 0 for `WM_QUIT` and -1 for errors.
                while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {}
                // SAFETY: set by this thread.
                let _ = unsafe { UnhookWindowsHookEx(hook) };
                WATCH.set(None);
            })?;
        let thread_id = started.recv().map_err(io::Error::other)??;
        Ok(Shortcuts {
            thread_id,
            thread: Some(thread),
        })
    }
}

impl Drop for Shortcuts {
    fn drop(&mut self) {
        // SAFETY: plain call. The thread runs until it gets this, so the number is still its own.
        let is_told =
            unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok();
        if let Some(thread) = self.thread.take().filter(|_| is_told) {
            let _ = thread.join();
        }
    }
}

struct Watch {
    events: UnboundedSender<AppEvent>,
    watched: Arc<Mutex<Watched>>,
    /// In the order of [`in_order`].
    held: Vec<u16>,
}

thread_local! {
    /// The hook procedure gets nothing of its own, and is only called on the thread that set it.
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

/// Windows takes the hook away from programs that answer slowly, so this only looks and tells.
/// Every key also goes on to the program in front.
unsafe extern "system" fn key_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for `HC_ACTION`, `lparam` points to this for the length of the call.
        let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let key = same_on_both_sides(key.vkCode as u16);
        match wparam.0 as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => WATCH.with_borrow_mut(|watch| {
                if let Some(watch) = watch {
                    watch.pressed(key, is_down);
                }
            }),
            WM_KEYUP | WM_SYSKEYUP => WATCH.with_borrow_mut(|watch| {
                if let Some(watch) = watch {
                    watch.released(key);
                }
            }),
            _ => {}
        }
    }
    // SAFETY: passes on what Windows gave.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

impl Watch {
    fn pressed(&mut self, key: u16, is_down: impl Fn(u16) -> bool) {
        if self.held.contains(&key) {
            // Held down long enough to repeat.
            return;
        }
        // A key that was let go while another desktop was in front, such as the one that asks
        // for an administrator, never said so.
        self.held.retain(|held| is_down(*held));
        self.held.push(key);
        self.held = in_order(&self.held);
        let Ok(watched) = self.watched.lock() else {
            return;
        };
        let event = if watched.is_recording {
            AppEvent::KeysHeld(self.held.clone())
        } else if watched.shortcuts.contains(&self.held) {
            AppEvent::Shortcut(self.held.clone())
        } else {
            return;
        };
        drop(watched);
        let _ = self.events.unbounded_send(event);
    }

    fn released(&mut self, key: u16) {
        self.held.retain(|held| *held != key);
        let is_recording = self.watched.lock().is_ok_and(|it| it.is_recording);
        if self.held.is_empty() && is_recording {
            let _ = self.events.unbounded_send(AppEvent::KeysReleased);
        }
    }
}

fn is_down(key: u16) -> bool {
    // SAFETY: plain call. The highest bit says the key is down.
    let state = unsafe { GetAsyncKeyState(i32::from(key)) };
    state < 0
}

/// Both Ctrl keys are the same one for a shortcut, and so on.
fn same_on_both_sides(key: u16) -> u16 {
    let key = VIRTUAL_KEY(key);
    let same = match key {
        VK_LCONTROL | VK_RCONTROL => VK_CONTROL,
        VK_LSHIFT | VK_RSHIFT => VK_SHIFT,
        VK_LMENU | VK_RMENU => VK_MENU,
        VK_RWIN => VK_LWIN,
        _ => key,
    };
    same.0
}

/// Ctrl, Shift, Alt and Windows first, as people write them, then the others by their codes. A
/// shortcut is the same whichever order its keys were pressed in.
pub fn in_order(keys: &[u16]) -> Vec<u16> {
    const MODIFIERS: [VIRTUAL_KEY; 4] = [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN];
    let rank = |key: &u16| {
        let modifier = MODIFIERS.iter().position(|it| it.0 == *key);
        (modifier.unwrap_or(MODIFIERS.len()), *key)
    };
    let mut keys = keys
        .iter()
        .map(|key| same_on_both_sides(*key))
        .collect::<Vec<_>>();
    keys.sort_by_key(rank);
    keys.dedup();
    keys
}

/// Escape alone stops the recording of a shortcut instead.
pub fn is_cancel(keys: &[u16]) -> bool {
    keys == [VK_ESCAPE.0]
}

/// For example "Ctrl+Shift+F5".
pub fn describe(keys: &[u16]) -> String {
    keys.iter()
        .map(|key| key_name(*key))
        .collect::<Vec<_>>()
        .join("+")
}

pub fn key_name(key: u16) -> String {
    let fixed = match key {
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0c => "Clear",
        0x0d => "Enter",
        0x10 => "Shift",
        0x11 => "Ctrl",
        0x12 => "Alt",
        0x13 => "Pause",
        0x14 => "Caps Lock",
        0x1b => "Esc",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2c => "Print Screen",
        0x2d => "Insert",
        0x2e => "Delete",
        0x5b => "Win",
        0x5d => "Menu",
        0x6a => "Num *",
        0x6b => "Num +",
        0x6d => "Num -",
        0x6e => "Num .",
        0x6f => "Num /",
        0x90 => "Num Lock",
        0x91 => "Scroll Lock",
        0xad => "Mute",
        0xae => "Volume Down",
        0xaf => "Volume Up",
        0xb0 => "Next Track",
        0xb1 => "Previous Track",
        0xb2 => "Stop Media",
        0xb3 => "Play/Pause",
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.to_owned();
    }
    match key {
        0x30..=0x39 | 0x41..=0x5a => char::from(key as u8).to_string(),
        0x60..=0x69 => format!("Num {}", key - 0x60),
        0x70..=0x87 => format!("F{}", key - 0x6f),
        _ => name_on_this_keyboard(key).unwrap_or_else(|| format!("Key {key}")),
    }
}

/// What the keyboard layout calls a key, such as "ß" or "Ö" for the keys next to Enter.
fn name_on_this_keyboard(key: u16) -> Option<String> {
    // SAFETY: plain calls, with a buffer for the name.
    unsafe {
        let scan = MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC);
        if scan == 0 {
            return None;
        }
        let mut name = [0u16; 64];
        let length = GetKeyNameTextW((scan << 16) as i32, &mut name);
        let length = usize::try_from(length).ok().filter(|it| *it > 0)?;
        Some(String::from_utf16_lossy(&name[..length]))
    }
}

#[cfg(test)]
mod tests {
    use futures::channel::mpsc::unbounded;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_A, VK_F5};

    use super::*;

    #[test]
    fn shortcuts_are_the_same_in_any_order() {
        let pressed = [VK_A.0, VK_RSHIFT.0, VK_F5.0, VK_LCONTROL.0, VK_A.0];
        let keys = in_order(&pressed);
        assert_eq!(keys, [VK_CONTROL.0, VK_SHIFT.0, VK_A.0, VK_F5.0]);
        assert_eq!(describe(&keys), "Ctrl+Shift+A+F5");
        assert_eq!(in_order(&keys), keys);
    }

    #[test]
    fn a_held_shortcut_is_told_once() {
        let (events, mut heard) = unbounded();
        let shortcut = in_order(&[VK_CONTROL.0, VK_A.0, VK_F5.0]);
        let watched = Arc::new(Mutex::new(Watched {
            shortcuts: vec![shortcut.clone()],
            is_recording: false,
        }));
        let mut watch = Watch {
            events,
            watched: watched.clone(),
            held: Vec::new(),
        };
        let still_down = |_| true;
        for key in [VK_F5.0, VK_LCONTROL.0, VK_A.0] {
            watch.pressed(same_on_both_sides(key), still_down);
        }
        assert!(matches!(heard.try_recv(), Ok(AppEvent::Shortcut(keys)) if keys == shortcut));
        watch.pressed(VK_A.0, still_down);
        assert!(heard.try_recv().is_err(), "a repeat isn't a new press");

        // One more key makes another shortcut.
        watch.pressed(VK_SHIFT.0, still_down);
        assert!(heard.try_recv().is_err());
        // Ctrl and A were let go where nobody saw it.
        watch.released(VK_SHIFT.0);
        watch.pressed(VK_SHIFT.0, |key| key == VK_F5.0);
        assert_eq!(watch.held, [VK_SHIFT.0, VK_F5.0]);

        watched.lock().unwrap().is_recording = true;
        watch.pressed(VK_A.0, still_down);
        let all = in_order(&[VK_SHIFT.0, VK_F5.0, VK_A.0]);
        assert!(matches!(heard.try_recv(), Ok(AppEvent::KeysHeld(keys)) if keys == all));
        for key in all {
            watch.released(key);
        }
        assert!(matches!(heard.try_recv(), Ok(AppEvent::KeysReleased)));
        assert!(
            heard.try_recv().is_err(),
            "told once, when the last one goes up"
        );
    }

    #[test]
    fn the_hook_starts_and_stops() {
        let (events, _heard) = unbounded();
        let shortcuts = Shortcuts::start(events, Arc::default()).unwrap();
        drop(shortcuts);
    }
}
