// SPDX-License-Identifier: MIT
//! Resident part: a low-level keyboard hook that notices Space/arrows/Esc in Explorer,
//! and a tray icon. The hook only posts a message; all work happens on the UI thread.

use crate::preview::{self, MSG_HIDE, MSG_SHOW};
use crate::{TOOL, WINDOW_CLASS, explorer};
use lbf_i18n::{Arg, tr, tr_args};
use lbf_ui::dialogs::{self, Icon};
use lbf_ui::tray::{self, TrayIcon};
use lbf_ui::window::{self, WindowSpec};
use lbf_ui::{Handler, UiHandle, Win};
use lbf_win::registry::{HKEY_CURRENT_USER, RegKey};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const MSG_KEY: u32 = lbf_ui::WM_TOOL + 1;
const MSG_TRAY: u32 = lbf_ui::WM_TOOL + 2;
const MSG_START: u32 = lbf_ui::WM_TOOL + 3;
const TIMER_FOLLOW: usize = 1;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "LBF Glance";
const M_AUTOSTART: u16 = 900;
const M_ABOUT: u16 = 901;
const M_EXIT: u16 = 999;

static MAIN: AtomicIsize = AtomicIsize::new(0);

struct App {
    preview: Option<Win>,
    hook: Option<HHOOK>,
    tray: Option<TrayIcon>,
    explorer: HWND,
    shown: Option<PathBuf>,
    taskbar_created: u32,
    start_args: Vec<String>,
}

pub fn run(args: Vec<String>) {
    let app = App {
        preview: None,
        hook: None,
        tray: None,
        explorer: HWND::default(),
        shown: None,
        taskbar_created: tray::taskbar_created_message(),
        start_args: args,
    };
    let spec = WindowSpec {
        class: WINDOW_CLASS.into(),
        title: tr("app-title"),
        width: 10,
        height: 10,
        min_width: 1,
        min_height: 1,
        accept_files: false,
        main: true,
        popup: true,
    };
    if window::create(spec, Box::new(app)).is_ok() {
        lbf_ui::run();
    }
}

fn class_is(h: HWND, names: &[&str]) -> bool {
    let c = explorer::class_of(h);
    names.iter().any(|n| *n == c)
}

/// True when keyboard focus is in an Explorer/desktop item view (not rename, address or search boxes).
fn explorer_view_focused() -> Option<HWND> {
    // SAFETY: foreground/focus queries.
    unsafe {
        let fg = GetForegroundWindow();
        if !class_is(fg, &["CabinetWClass", "ExploreWClass", "Progman", "WorkerW"]) {
            return None;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        GetGUIThreadInfo(tid, &mut gi).ok()?;
        (class_is(gi.hwndFocus, &["DirectUIHWND", "SysListView32"]) && gi.hwndCaret.is_invalid()).then_some(fg)
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: hook contract; KBDLLHOOKSTRUCT valid for HC_ACTION.
    unsafe {
        if code == HC_ACTION as i32 && matches!(wparam.0 as u32, WM_KEYDOWN) {
            let k = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
            let vk = k.vkCode;
            let interesting = matches!(vk, 0x20 | 0x1B | 0x0D | 0x21..=0x28);
            let mods = [VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN].iter().any(|m| GetAsyncKeyState(m.0 as i32) < 0);
            if interesting
                && !mods
                && let Some(fg) = explorer_view_focused()
            {
                let main = MAIN.load(Ordering::Relaxed);
                if main != 0 {
                    let _ = PostMessageW(Some(HWND(main as *mut _)), MSG_KEY, WPARAM(vk as usize), LPARAM(fg.0 as isize));
                }
            }
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

impl App {
    fn preview_handle(&self) -> Option<UiHandle> {
        self.preview.map(|p| p.handle())
    }

    fn visible(&self) -> bool {
        self.preview.is_some_and(|p| preview::visible(p.hwnd))
    }

    fn show(&mut self, path: PathBuf) {
        if let Some(h) = self.preview_handle() {
            self.shown = Some(path.clone());
            h.post(MSG_SHOW, path);
        }
    }

    fn hide(&mut self) {
        self.shown = None;
        if let Some(h) = self.preview_handle() {
            h.signal(MSG_HIDE, 0);
        }
    }

    fn autostart_enabled() -> bool {
        lbf_win::registry::read_string(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).is_some()
    }

    fn set_autostart(on: bool) {
        if let Ok(k) = RegKey::create(HKEY_CURRENT_USER, RUN_KEY) {
            if on {
                let exe = lbf_win::process::current_exe().display().to_string();
                let _ = k.set_string(RUN_VALUE, &format!("\"{exe}\" --background"));
            } else {
                let _ = k.delete_value(RUN_VALUE);
            }
        }
    }

    fn handle_args(&mut self, args: &[String]) {
        if let Some(p) = args.iter().find(|a| !a.starts_with("--")) {
            self.show(PathBuf::from(p));
        }
    }
}

impl Handler for App {
    fn on_create(&mut self, w: Win) {
        MAIN.store(w.hwnd.0 as isize, Ordering::Relaxed);
        self.preview = preview::create();
        // SAFETY: global low-level keyboard hook owned by this process; removed in on_destroy.
        unsafe {
            let hinst = GetModuleHandleW(None).ok().map(|h| h.into());
            self.hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hinst, 0).ok();
        }
        self.tray = Some(TrayIcon::add(w.hwnd, 1, MSG_TRAY, window::app_icon(true, w.dpi()), &tr("tray-tip")));
        w.handle().signal(MSG_START, 0);
    }

    fn on_forwarded_args(&mut self, _w: Win, args: Vec<String>) {
        self.handle_args(&args);
    }

    fn on_timer(&mut self, w: Win, _id: usize) {
        w.kill_timer(TIMER_FOLLOW);
        if !self.visible() {
            return;
        }
        if let Some(p) = explorer::selected_path(self.explorer)
            && self.shown.as_ref() != Some(&p)
        {
            self.show(p);
        }
    }

    fn on_app(&mut self, w: Win, msg: u32, wparam: WPARAM, lparam: LPARAM) {
        match msg {
            MSG_START => {
                let args = std::mem::take(&mut self.start_args);
                self.handle_args(&args);
            }
            MSG_KEY => {
                self.explorer = HWND(lparam.0 as *mut _);
                match wparam.0 as u32 {
                    0x20 => {
                        if self.visible() {
                            self.hide();
                        } else if let Some(p) = explorer::selected_path(self.explorer) {
                            self.show(p);
                        }
                    }
                    0x1B | 0x0D => {
                        if self.visible() {
                            self.hide();
                        }
                    }
                    // Navigation: let Explorer move the selection first, then follow it.
                    _ if self.visible() => w.set_timer(TIMER_FOLLOW, 60),
                    _ => {}
                }
            }
            MSG_TRAY => {
                if matches!((lparam.0 & 0xFFFF) as u32, 0x007B | 0x0205 | 0x0202 | 0x0400) {
                    let check = |b: bool, s: String| if b { format!("✓ {s}") } else { s };
                    let items = [
                        Some((M_AUTOSTART, check(Self::autostart_enabled(), tr("menu-autostart")))),
                        None,
                        Some((M_ABOUT, tr("menu-about"))),
                        Some((M_EXIT, tr("menu-exit"))),
                    ];
                    let refs: Vec<tray::MenuItem> = items.iter().map(|i| i.as_ref().map(|(id, s)| (*id, s.as_str()))).collect();
                    match tray::popup_menu(w.hwnd, &refs) {
                        Some(M_AUTOSTART) => Self::set_autostart(!Self::autostart_enabled()),
                        Some(M_ABOUT) => {
                            let text = tr_args("about-text", &[("name", Arg::from(TOOL.name)), ("version", Arg::from(TOOL.version))]);
                            dialogs::message(None, &format!("{text}\n\n{}", tr("tray-tip")), &tr("about"), Icon::Info);
                        }
                        Some(M_EXIT) => w.close(),
                        _ => {}
                    }
                }
            }
            m if m == self.taskbar_created => {
                self.tray = Some(TrayIcon::add(w.hwnd, 1, MSG_TRAY, window::app_icon(true, w.dpi()), &tr("tray-tip")));
            }
            _ => {}
        }
    }

    fn on_destroy(&mut self, _w: Win) {
        MAIN.store(0, Ordering::Relaxed);
        if let Some(h) = self.hook.take() {
            // SAFETY: our hook.
            unsafe {
                let _ = UnhookWindowsHookEx(h);
            }
        }
        if let Some(p) = self.preview.take() {
            // SAFETY: destroy the preview window (bypasses its hide-on-close).
            unsafe {
                let _ = DestroyWindow(p.hwnd);
            }
        }
        self.tray = None;
    }
}
