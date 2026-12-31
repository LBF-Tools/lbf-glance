// SPDX-License-Identifier: MIT
//! The low-level keyboard hook. It has a thread of its own: Windows waits for it at every key press in every program, so
//! nothing slow (a large picture, a preview handler) may run there. It takes no key away and only posts a message.

use crate::explorer;
use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const SPACE: u32 = 0x20;
pub const ENTER: u32 = 0x0D;
pub const ESCAPE: u32 = 0x1B;

/// Explorer finds a file by the letters of its name typed one after another. A space that soon after a letter is part of
/// the name.
const TYPE_AHEAD_MS: u32 = 1000;

static TARGET: AtomicIsize = AtomicIsize::new(0);
static MESSAGE: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
struct Key {
    vk: u32,
    down: bool,
    /// Milliseconds, may start again from zero.
    time: u32,
    /// Ctrl, Alt or a Windows key is held.
    command: bool,
    shift: bool,
}

#[derive(Default)]
struct Keys {
    space_down: bool,
    /// When a character was typed last — not which one.
    typed_at: Option<u32>,
}

impl Keys {
    /// Whether this key press means something for the preview. `in_view` is asked last: is a list of files in front?
    fn wanted(&mut self, k: Key, in_view: impl FnOnce() -> bool) -> bool {
        if !k.down {
            if k.vk == SPACE {
                self.space_down = false;
            }
            return false;
        }
        if k.command {
            return false;
        }
        match k.vk {
            // Letters, digits, the number pad and the keys for punctuation.
            0x30..=0x5A | 0x60..=0x6F | 0xBA..=0xE2 => {
                self.typed_at = Some(k.time);
                false
            }
            SPACE => {
                // A key held down reports itself again and again.
                if std::mem::replace(&mut self.space_down, true) {
                    return false;
                }
                if self.typed_at.is_some_and(|t| k.time.wrapping_sub(t) < TYPE_AHEAD_MS) {
                    self.typed_at = Some(k.time);
                    return false;
                }
                !k.shift && in_view()
            }
            ENTER | ESCAPE | 0x21..=0x28 => in_view(),
            _ => false,
        }
    }
}

/// The Explorer window or desktop whose list of files has the keyboard (not the rename, address or search box).
fn view_with_focus() -> Option<HWND> {
    // SAFETY: foreground/focus queries.
    unsafe {
        let fg = GetForegroundWindow();
        if !matches!(explorer::class_of(fg).as_str(), "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW") {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(tid, &mut gi).ok()?;
        is_file_list(&explorer::class_of(gi.hwndFocus), !gi.hwndCaret.is_invalid()).then_some(fg)
    }
}

fn is_file_list(focus_class: &str, caret: bool) -> bool {
    matches!(focus_class, "DirectUIHWND" | "SysListView32") && !caret
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    thread_local! {
        static KEYS: RefCell<Keys> = RefCell::default();
    }
    // SAFETY: hook contract; KBDLLHOOKSTRUCT valid for HC_ACTION.
    unsafe {
        if code == HC_ACTION as i32 {
            let k = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let held = |keys: &[u16]| keys.iter().any(|v| GetAsyncKeyState(*v as i32) < 0);
            let key = Key {
                vk: k.vkCode,
                down: matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN),
                time: k.time,
                command: held(&[VK_CONTROL.0, VK_MENU.0, VK_LWIN.0, VK_RWIN.0]),
                shift: held(&[VK_SHIFT.0]),
            };
            let mut view = None;
            let wanted = KEYS.with(|s| {
                s.borrow_mut().wanted(key, || {
                    view = view_with_focus();
                    view.is_some()
                })
            });
            if let (true, Some(view)) = (wanted, view) {
                let target = HWND(TARGET.load(Ordering::Relaxed) as *mut _);
                let _ = PostMessageW(Some(target), MESSAGE.load(Ordering::Relaxed), WPARAM(key.vk as usize), LPARAM(view.0 as isize));
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

pub struct Hook {
    thread: u32,
}

impl Hook {
    /// `msg` arrives at `target` with the key and the Explorer window. None: Windows refused.
    pub fn start(target: HWND, msg: u32) -> Option<Hook> {
        TARGET.store(target.0 as isize, Ordering::Relaxed);
        MESSAGE.store(msg, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // SAFETY: the hook belongs to this thread, which handles messages until it is told to stop.
            unsafe {
                let hinst = GetModuleHandleW(None).ok().map(|h| h.into());
                let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hinst, 0).ok();
                let mut m = MSG::default();
                // Makes the message queue, so that WM_QUIT finds it.
                let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
                let _ = tx.send(hook.is_some().then(|| GetCurrentThreadId()));
                let Some(hook) = hook else { return };
                while GetMessageW(&mut m, None, 0, 0).0 > 0 {}
                let _ = UnhookWindowsHookEx(hook);
            }
        });
        rx.recv().ok().flatten().map(|thread| Hook { thread })
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        // SAFETY: a message to our own thread; Windows removes the hook itself if the process ends first.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: u32, time: u32) -> Key {
        Key { vk, down: true, time, command: false, shift: false }
    }
    fn up(vk: u32, time: u32) -> Key {
        Key { down: false, ..key(vk, time) }
    }
    const A: u32 = 0x41;

    #[test]
    fn space_opens_once_per_press() {
        let mut k = Keys::default();
        assert!(k.wanted(key(SPACE, 5000), || true));
        // Held down for a while.
        for t in 0..20 {
            assert!(!k.wanted(key(SPACE, 5500 + t * 30), || true));
        }
        assert!(!k.wanted(up(SPACE, 6200), || true));
        assert!(k.wanted(key(SPACE, 6300), || true));
        // Not in a list of files (a text box, another program).
        assert!(!k.wanted(up(SPACE, 6400), || true));
        assert!(!k.wanted(key(SPACE, 6500), || false));
    }

    #[test]
    fn a_name_typed_to_find_a_file_may_have_spaces() {
        let mut k = Keys::default();
        assert!(!k.wanted(key(A, 1000), || true));
        assert!(!k.wanted(key(SPACE, 1200), || true), "my file");
        k.wanted(up(SPACE, 1250), || true);
        // The next word came slowly, but still belongs to the name.
        assert!(!k.wanted(key(SPACE, 2100), || true));
        k.wanted(up(SPACE, 2150), || true);
        assert!(k.wanted(key(SPACE, 3200), || true));
        // The clock starts again from zero after 49 days.
        let mut k = Keys::default();
        k.wanted(key(A, u32::MAX - 100), || true);
        assert!(!k.wanted(key(SPACE, 200), || true));
    }

    #[test]
    fn shortcuts_are_left_alone() {
        let mut k = Keys::default();
        assert!(!k.wanted(Key { command: true, ..key(SPACE, 1) }, || true));
        assert!(!k.wanted(Key { shift: true, ..key(SPACE, 1) }, || true));
        assert!(k.wanted(Key { shift: true, ..key(0x28, 1) }, || true), "Shift+Down moves the selection");
        assert!(k.wanted(key(ESCAPE, 2), || true));
        assert!(!k.wanted(key(0x2E, 2), || true), "Delete");
    }

    #[test]
    fn text_boxes_are_not_file_lists() {
        assert!(is_file_list("DirectUIHWND", false) && is_file_list("SysListView32", false));
        // Rename box, search and address box (Windows 10, Windows 11).
        for c in ["Edit", "RICHEDIT50W", "Windows.UI.Input.InputSite.WindowClass", "Microsoft.UI.Content.DesktopChildSiteBridge", ""] {
            assert!(!is_file_list(c, false), "{c}");
        }
        assert!(!is_file_list("DirectUIHWND", true));
    }
}
