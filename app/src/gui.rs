// SPDX-License-Identifier: MIT
//! Resident part: what the keyboard hook reports, following the selection in Explorer, and the tray icon.

use crate::hook::{self, Hook};
use crate::preview::{self, MSG_HIDE, MSG_SHOW};
use crate::{TOOL, WINDOW_CLASS, explorer};
use lbf_i18n::{Arg, tr, tr_args};
use lbf_ui::dialogs::{self, Icon};
use lbf_ui::tray::{self, TrayIcon};
use lbf_ui::window::{self, WindowSpec};
use lbf_ui::{Handler, UiHandle, Win};
use lbf_win::registry::{HKEY_CURRENT_USER, RegKey};
use std::path::PathBuf;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

const MSG_KEY: u32 = lbf_ui::WM_TOOL + 1;
const MSG_TRAY: u32 = lbf_ui::WM_TOOL + 2;
const MSG_START: u32 = lbf_ui::WM_TOOL + 3;
/// While a preview is open: is the file still the selected one? Soon after an arrow key, then again and again, because
/// Explorer may need longer, and the mouse, letters and deleting change the selection too.
const TIMER_FOLLOW: usize = 1;
const FOLLOW_KEY_MS: u32 = 60;
const FOLLOW_MS: u32 = 400;
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "LBF Glance";
const M_AUTOSTART: u16 = 900;
const M_ABOUT: u16 = 901;
const M_EXIT: u16 = 999;

struct App {
    preview: Option<Win>,
    hook: Option<Hook>,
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

impl App {
    fn preview_handle(&self) -> Option<UiHandle> {
        self.preview.map(|p| p.handle())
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
            // Not from Explorer: there is no selection to follow.
            self.explorer = HWND::default();
            self.show(PathBuf::from(p));
        } else if !args.iter().any(|a| a == "--background")
            && let Some(t) = &self.tray
        {
            // Started by hand: nothing else tells that it is running.
            t.notify(&tr("app-title"), &tr("tray-tip"));
        }
    }
}

impl Handler for App {
    fn on_create(&mut self, w: Win) {
        self.preview = preview::create();
        self.tray = Some(TrayIcon::add(w.hwnd, 1, MSG_TRAY, window::app_icon(true, w.dpi()), &tr("tray-tip")));
        // For tests: previews without listening to the keyboard.
        if !self.start_args.iter().any(|a| a == "--no-hook") {
            self.hook = Hook::start(w.hwnd, MSG_KEY);
            if self.hook.is_none()
                && let Some(t) = &self.tray
            {
                t.notify(&tr("app-title"), &tr("hook-failed"));
            }
        }
        w.handle().signal(MSG_START, 0);
    }

    fn on_forwarded_args(&mut self, _w: Win, args: Vec<String>) {
        self.handle_args(&args);
    }

    fn on_timer(&mut self, w: Win, _id: usize) {
        if !preview::active() || !explorer::exists(self.explorer) {
            w.kill_timer(TIMER_FOLLOW);
            return;
        }
        w.set_timer(TIMER_FOLLOW, FOLLOW_MS);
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
                    _ if !preview::active() => {
                        if wparam.0 as u32 == hook::SPACE
                            && let Some(p) = explorer::selected_path(self.explorer)
                        {
                            self.show(p);
                            w.set_timer(TIMER_FOLLOW, FOLLOW_MS);
                        }
                    }
                    hook::SPACE | hook::ESCAPE | hook::ENTER => self.hide(),
                    // Navigation: let Explorer move the selection first, then follow it.
                    _ => w.set_timer(TIMER_FOLLOW, FOLLOW_KEY_MS),
                }
            }
            MSG_TRAY => {
                // For one click Windows sends both the mouse message and NIN_SELECT or WM_CONTEXTMENU: only the latter count.
                if matches!((lparam.0 & 0xFFFF) as u32, 0x007B | 0x0400 | 0x0401) {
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
                // The old icon object goes first: dropping it later would remove the new icon.
                self.tray = None;
                self.tray = Some(TrayIcon::add(w.hwnd, 1, MSG_TRAY, window::app_icon(true, w.dpi()), &tr("tray-tip")));
            }
            _ => {}
        }
    }

    fn on_destroy(&mut self, _w: Win) {
        self.hook = None;
        if let Some(p) = self.preview.take() {
            // SAFETY: destroy the preview window (bypasses its hide-on-close).
            unsafe {
                let _ = DestroyWindow(p.hwnd);
            }
        }
        self.tray = None;
    }
}
