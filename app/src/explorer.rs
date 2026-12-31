// SPDX-License-Identifier: MIT
//! Finds the selected item in the foreground Explorer window (active tab) or on the desktop.

use std::path::PathBuf;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, IDispatch, IServiceProvider};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, IsWindow, IsWindowVisible};
use windows::core::Interface;

pub fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: valid buffer.
    let n = unsafe { GetClassNameW(h, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

pub fn exists(h: HWND) -> bool {
    // SAFETY: plain query.
    unsafe { !h.is_invalid() && IsWindow(Some(h)).as_bool() }
}

fn folder_view(disp: &IDispatch) -> Option<IFolderView2> {
    // SAFETY: COM calls on valid interfaces.
    unsafe {
        let sp: IServiceProvider = disp.cast().ok()?;
        let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser).ok()?;
        let view = browser.QueryActiveShellView().ok()?;
        // Windows 11 Explorer tabs share one top-level window; inactive tabs have hidden views.
        if let Ok(vh) = view.GetWindow()
            && !IsWindowVisible(vh).as_bool()
        {
            return None;
        }
        view.cast().ok()
    }
}

/// Path of the first selected item in `top` (an Explorer window or the desktop).
pub fn selected_path(top: HWND) -> Option<PathBuf> {
    // SAFETY: COM calls on valid interfaces; VARIANTs are owned locally.
    unsafe {
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
        let fv = if matches!(class_of(top).as_str(), "Progman" | "WorkerW") {
            let loc = VARIANT::from(0i32); // CSIDL_DESKTOP
            let mut hwnd = 0i32;
            let disp = windows.FindWindowSW(&loc, &VARIANT::default(), SWC_DESKTOP, &mut hwnd, SWFO_NEEDDISPATCH).ok()?;
            folder_view(&disp)?
        } else {
            let count = windows.Count().ok()?;
            (0..count).find_map(|i| {
                let disp = windows.Item(&VARIANT::from(i)).ok()?;
                let app: IWebBrowserApp = disp.cast().ok()?;
                if app.HWND().ok()?.0 != top.0 as isize {
                    return None;
                }
                folder_view(&disp)
            })?
        };
        let items = fv.GetSelection(false).ok()?;
        if items.GetCount().ok()? == 0 {
            return None;
        }
        let item = items.GetItemAt(0).ok()?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = name.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(name.0 as *const _));
        s.map(PathBuf::from)
    }
}
