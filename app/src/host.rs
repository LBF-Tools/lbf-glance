// SPDX-License-Identifier: MIT
//! Installed preview handlers (PDF, Office, …): programs of others. They run in a process of their own, and a thread of
//! ours talks to them, so one that hangs or crashes cannot stop Glance.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, IStream, STGM_READ, STGM_SHARE_DENY_NONE};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Shell::PropertiesSystem::{IInitializeWithFile, IInitializeWithStream};
use windows::Win32::UI::Shell::{IInitializeWithItem, IPreviewHandler, IShellItem, SHCreateItemFromParsingName, SHCreateMemStream, SHCreateStreamOnFileEx};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_QUIT};
use windows::core::{GUID, Interface, PCWSTR};

const MSG_RECT: u32 = WM_APP + 1;
/// Files up to this size are given to the handler as a copy in memory: the file itself stays free.
const IN_MEMORY: u64 = 48 << 20;

pub struct Host {
    thread: u32,
    ended: Receiver<()>,
}

impl Host {
    /// Opens the preview inside of `parent`. `done(true)` is called (on another thread) when it is there, `done(false)` when
    /// the handler cannot show the file, and nothing if it never answers.
    pub fn open(clsid: GUID, path: PathBuf, parent: HWND, rect: RECT, done: impl FnOnce(bool) + Send + 'static) -> Host {
        let (tx, ended) = channel();
        let (tx_id, id) = channel();
        let parent = parent.0 as isize;
        std::thread::spawn(move || {
            let mut m = MSG::default();
            // SAFETY: makes the message queue of this thread, so that nothing sent to it gets lost.
            unsafe {
                let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
                let _ = tx_id.send(GetCurrentThreadId());
            }
            let com = lbf_win::com::ComGuard::sta();
            let handler = open(&clsid, &path, HWND(parent as *mut _), rect);
            done(handler.is_some());
            if let Some(h) = &handler {
                // SAFETY: a plain message loop; the RECT was boxed by `set_rect`.
                unsafe {
                    while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                        if m.message == MSG_RECT {
                            let r = lbf_ui::post::take::<RECT>(m.lParam);
                            let _ = h.SetRect(&r);
                        } else {
                            windows::Win32::UI::WindowsAndMessaging::DispatchMessageW(&m);
                        }
                    }
                    // Lets go of the file.
                    let _ = h.Unload();
                }
            }
            drop(handler);
            drop(com);
            let _ = tx.send(());
        });
        Host { thread: id.recv().unwrap_or(0), ended }
    }

    pub fn set_rect(&self, r: RECT) {
        let raw = Box::into_raw(Box::new(r));
        // SAFETY: our thread takes the box; if it has ended, we take it back.
        unsafe {
            if PostThreadMessageW(self.thread, MSG_RECT, WPARAM(0), LPARAM(raw as isize)).is_err() {
                drop(Box::from_raw(raw));
            }
        }
    }

    /// Closes the preview and waits a moment for it (at the end of the program).
    pub fn close_and_wait(self) {
        self.close();
        let _ = self.ended.recv_timeout(Duration::from_millis(500));
    }

    fn close(&self) {
        // SAFETY: a message to our own thread.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.close();
    }
}

fn stream(path: &Path) -> Option<IStream> {
    if std::fs::metadata(path).ok()?.len() <= IN_MEMORY {
        let bytes = std::fs::read(path).ok()?;
        // SAFETY: copies the bytes.
        return unsafe { SHCreateMemStream(Some(&bytes)) };
    }
    let w = lbf_win::wide::wide_path(path);
    // SAFETY: valid path.
    unsafe { SHCreateStreamOnFileEx(PCWSTR(w.as_ptr()), (STGM_READ | STGM_SHARE_DENY_NONE).0, 0, false, None).ok() }
}

/// Only in another process: a handler that must run inside of this one is not used.
fn open(clsid: &GUID, path: &Path, parent: HWND, rect: RECT) -> Option<IPreviewHandler> {
    let w = lbf_win::wide::wide_path(path);
    // SAFETY: COM activation and initialization with local, valid arguments.
    unsafe {
        let ph: IPreviewHandler = CoCreateInstance(clsid, None, CLSCTX_LOCAL_SERVER).ok()?;
        // A stream first, as Explorer does: the handler never learns the path and does not hold the file.
        let mut ok = ph.cast::<IInitializeWithStream>().is_ok_and(|i| stream(path).is_some_and(|s| i.Initialize(&s, STGM_READ.0).is_ok()));
        if !ok && let (Ok(i), Ok(item)) = (ph.cast::<IInitializeWithItem>(), SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(w.as_ptr()), None)) {
            ok = i.Initialize(&item, STGM_READ.0).is_ok();
        }
        if !ok && let Ok(i) = ph.cast::<IInitializeWithFile>() {
            ok = i.Initialize(PCWSTR(w.as_ptr()), STGM_READ.0).is_ok();
        }
        if !ok {
            return None;
        }
        ph.SetWindow(parent, &rect).ok()?;
        ph.DoPreview().ok()?;
        Some(ph)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handler_that_cannot_be_started_is_reported() {
        let (tx, rx) = channel();
        let nobody = GUID::from_u128(0x5d3c_7f2e_0001_4b1e_9f10_2b6a_7c55_0a11);
        let h = Host::open(nobody, PathBuf::from("a.none"), HWND::default(), RECT::default(), move |ok| {
            let _ = tx.send(ok);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(false));
        // Its thread is gone: neither call may crash.
        h.set_rect(RECT::default());
        h.close_and_wait();
    }
}
