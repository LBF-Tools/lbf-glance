// SPDX-License-Identifier: MIT
//! The preview window: images, text/code, folders, installed preview handlers, file info. Files are read by `load` on other
//! threads; the window only shows what arrives.

use crate::host::Host;
use crate::load::{self, Body, Card, Loaded, Options, Row, Thumb};
use lbf_editor::{Editor, languages, msg::*, style};
use lbf_i18n::{Arg, format_size, tr, tr_args};
use lbf_ui::dialogs::{self, Icon};
use lbf_ui::font::FontKind;
use lbf_ui::layout::Rect;
use lbf_ui::theme::{self, CtlKind, TextColor};
use lbf_ui::window::{self, WindowSpec};
use lbf_ui::{Ctl, Flow, Handler, Win};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "LBF.Glance.Preview";
pub const MSG_SHOW: u32 = lbf_ui::WM_TOOL + 20;
pub const MSG_HIDE: u32 = lbf_ui::WM_TOOL + 21;
const MSG_FOLDER: u32 = lbf_ui::WM_TOOL + 22;
const MSG_LOADED: u32 = lbf_ui::WM_TOOL + 23;
const MSG_HOSTED: u32 = lbf_ui::WM_TOOL + 24;
/// The file takes a while: say so instead of showing the one before.
const TIMER_BUSY: usize = 1;
/// The preview handler does not answer.
const TIMER_SILENT: usize = 2;

const SCI_SETSCROLLWIDTH: u32 = 2274;

/// A preview is shown or on its way.
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

const ID_NAME: u16 = 100;
const ID_DETAIL: u16 = 101;
const ID_OPEN: u16 = 102;
const ID_EDITOR: u16 = 103;
const ID_RICH: u16 = 104;
const ID_LIST: u16 = 105;
struct Bitmap {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: objects created by this module.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Wraps a 32-bpp DIB in a memory DC (top-down `bgra` of `w`×`h`).
fn bitmap_from(bgra: &[u8], w: i32, h: i32) -> Option<Bitmap> {
    // SAFETY: standard DIB-section creation and copy of exactly w*h*4 bytes.
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            return None;
        }
        std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, (w * h * 4) as usize);
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        Some(Bitmap { dc, bmp, old, w, h })
    }
}

enum Content {
    Empty,
    Image(Bitmap),
    /// Text, Markdown or a list: shown by a control.
    Control,
    Hosted(Host),
    Info(Card),
}

struct Ui {
    name: Ctl,
    detail: Ctl,
    open: Ctl,
    editor: Option<Editor>,
    /// Created on first use (loading msftedit.dll at start-up would slow every launch).
    rich: std::cell::OnceCell<Ctl>,
    list: std::cell::OnceCell<lbf_ui::ListView>,
}

impl Ui {
    fn rich(&self, w: Win) -> Ctl {
        *self.rich.get_or_init(|| {
            // SAFETY: loading a system DLL that registers RICHEDIT50W.
            unsafe {
                let _ = windows::Win32::System::LibraryLoader::LoadLibraryW(windows::core::w!("msftedit.dll"));
            }
            Ctl::raw(w, "RICHEDIT50W", "", (WS_CHILD | WS_VSCROLL).0 | 0x4 | 0x800 | 0x40, 0, ID_RICH)
        })
    }

    fn list(&self, w: Win) -> &lbf_ui::ListView {
        self.list.get_or_init(|| {
            let list = lbf_ui::ListView::create(w, ID_LIST);
            list.set_columns(&[
                (tr("col-name"), w.s(420), lbf_ui::listview::Align::Start),
                (tr("col-size"), w.s(100), lbf_ui::listview::Align::End),
                (tr("col-packed"), w.s(100), lbf_ui::listview::Align::End),
            ]);
            list
        })
    }
}

pub struct Preview {
    path: Option<PathBuf>,
    content: Content,
    ui: Option<Ui>,
    body: Rect,
    generation: Arc<AtomicU64>,
}

pub fn create() -> Option<Win> {
    let spec = WindowSpec {
        class: CLASS.into(),
        title: tr("app-title"),
        width: 900,
        height: 640,
        min_width: 320,
        min_height: 240,
        accept_files: false,
        main: false,
        popup: false,
    };
    window::create(spec, Box::new(Preview { path: None, content: Content::Empty, ui: None, body: Rect::default(), generation: Arc::new(AtomicU64::new(0)) }))
        .ok()
}

impl Preview {
    fn ui(&self) -> &Ui {
        self.ui.as_ref().expect("created")
    }

    fn unload(&mut self) {
        self.content = Content::Empty;
        if let Some(ui) = &self.ui {
            if let Some(r) = ui.rich.get() {
                r.show(false);
            }
            if let Some(l) = ui.list.get() {
                l.ctl().show(false);
                l.clear();
            }
        }
        if let Some(ed) = self.ui.as_ref().and_then(|u| u.editor) {
            // SAFETY: own child window.
            unsafe {
                let _ = ShowWindow(ed.0, SW_HIDE);
            }
            ed.send(SCI_SETREADONLY, 0, 0);
            ed.set_text("");
        }
    }

    fn hide(&mut self, w: Win) {
        ACTIVE.store(false, Ordering::Relaxed);
        w.kill_timer(TIMER_BUSY);
        w.kill_timer(TIMER_SILENT);
        self.unload();
        self.path = None;
        self.generation.fetch_add(1, Ordering::Relaxed);
        w.set_visible(false);
    }

    fn body_rect(&self) -> RECT {
        let b = self.body;
        RECT { left: b.x, top: b.y, right: b.right(), bottom: b.bottom() }
    }

    fn show(&mut self, w: Win, path: PathBuf) {
        ACTIVE.store(true, Ordering::Relaxed);
        // Shell parsing APIs reject forward slashes.
        let path = if path.to_string_lossy().contains('/') { PathBuf::from(path.to_string_lossy().replace('/', "\\")) } else { path };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        w.set_title(&format!("{name} — {}", tr("app-title")));
        self.ui().name.set_text(&lbf_i18n::ltr(&name));
        self.ui().detail.set_text("");
        self.path = Some(path.clone());
        if w.is_visible() {
            let r = w.client_rect();
            self.layout(w, r);
        }
        w.kill_timer(TIMER_SILENT);
        w.set_timer(TIMER_BUSY, 200);
        self.start_loading(w, path, true);
    }

    fn start_loading(&self, w: Win, path: PathBuf, handlers: bool) {
        let gen_ = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let (cx, cy) = window::cursor_pos();
        let area = window::work_area_at(cx, cy);
        let pal = theme::palette();
        let rgb = |c: u32| ((c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8);
        let code = if theme::is_dark() { (230, 160, 110) } else { (163, 21, 21) };
        let options = Options {
            side: area.w.max(area.h) as u32,
            thumb: w.s(256),
            bg: rgb(pal.bg.0),
            markdown: [rgb(pal.fg.0), rgb(pal.muted.0), code, rgb(pal.accent.0)],
            handlers,
        };
        let ui = w.handle();
        let current = Arc::clone(&self.generation);
        std::thread::spawn(move || {
            let _com = lbf_win::com::ComGuard::sta();
            let loaded = load::load(path, &options);
            if current.load(Ordering::Relaxed) == gen_ {
                ui.post(MSG_LOADED, (gen_, loaded));
            }
        });
    }

    /// Shows what was read. `gen_` is still the current one.
    fn loaded(&mut self, w: Win, gen_: u64, l: Loaded) {
        w.kill_timer(TIMER_BUSY);
        self.unload();
        // In Persian every part is an island: a number after "UTF-8" would be drawn as a piece of it.
        let dot = if lbf_i18n::is_rtl() { "\u{200F}  ·  \u{200F}" } else { "  ·  " };
        self.ui().detail.set_text(&l.detail.join(dot));
        let mut size = None;
        let mut handler = None;
        self.content = match l.body {
            Body::Image { bgra, w: iw, h: ih } => {
                size = Some((iw, ih));
                bitmap_from(&bgra, iw, ih).map_or(Content::Empty, Content::Image)
            }
            Body::Text(text) => {
                self.show_text(&l.path, &text);
                Content::Control
            }
            Body::Rich(rtf) => {
                let rich = self.ui().rich(w);
                set_rtf(rich, theme::palette().bg.0, &rtf);
                theme::apply_control(rich.0, CtlKind::ListView); // dark scroll bars
                rich.show(true);
                Content::Control
            }
            Body::Archive(rows) => {
                self.show_rows(w, &rows);
                Content::Control
            }
            Body::Handler(clsid) => {
                handler = Some(clsid);
                Content::Empty
            }
            Body::Folder(card) => {
                self.count_folder(w, l.path.clone(), gen_);
                Content::Info(card)
            }
            Body::Card(card) => Content::Info(card),
        };
        self.appear(w, size);
        if let Some(clsid) = handler {
            // It needs the final rectangle.
            let ui = w.handle();
            let host = Host::open(clsid, l.path, w.hwnd, self.body_rect(), move |ok| {
                ui.post(MSG_HOSTED, (gen_, ok));
            });
            self.content = Content::Hosted(host);
            w.set_timer(TIMER_SILENT, 4000);
        }
        w.invalidate();
    }

    fn show_text(&self, path: &std::path::Path, text: &str) {
        let Some(ed) = self.ui().editor else { return };
        let lang = languages::for_path(path);
        style::apply(ed, lang, theme::is_dark(), "Consolas", 10);
        ed.send(SCI_SETREADONLY, 0, 0);
        ed.set_text(text);
        ed.send(SCI_SETREADONLY, 1, 0);
        ed.send(SCI_EMPTYUNDOBUFFER, 0, 0);
        // As wide as the text; it grows by itself.
        ed.send(SCI_SETSCROLLWIDTH, 1, 0);
        theme::apply_control(ed.0, CtlKind::ListView); // dark scroll bars
        // SAFETY: own child window.
        unsafe {
            let _ = ShowWindow(ed.0, SW_SHOWNA);
        }
    }

    fn show_rows(&self, w: Win, rows: &[Row]) {
        let list = self.ui().list(w);
        // SAFETY: drawing is switched off while thousands of rows are added.
        let redraw = |on: usize| unsafe { SendMessageW(list.ctl().0, WM_SETREDRAW, Some(WPARAM(on)), None) };
        redraw(0);
        for [name, size, packed] in rows {
            list.push_row(&[name, size, packed]);
        }
        redraw(1);
        list.ctl().show(true);
    }

    /// Shows the window, the first time in a size that suits the content: pictures as large as they are, everything else
    /// like a page.
    fn appear(&mut self, w: Win, image: Option<(i32, i32)>) {
        if !w.is_visible() {
            let (cx, cy) = window::cursor_pos();
            let area = window::work_area_at(cx, cy);
            let (mut ww, mut wh) = (area.w * 55 / 100, area.h * 70 / 100);
            if let Some((iw, ih)) = image {
                let header = w.s(52);
                let s = ((area.w * 80 / 100) as f64 / iw as f64).min(((area.h * 80 / 100 - header) as f64) / ih as f64).min(1.0);
                ww = ((iw as f64 * s) as i32).max(w.s(360));
                wh = (ih as f64 * s) as i32 + header + w.s(40);
            }
            w.set_bounds(Rect::new(area.x + (area.w - ww) / 2, area.y + (area.h - wh) / 2, ww, wh));
        }
        // SAFETY: show on top without stealing focus from Explorer (arrow keys keep working there).
        unsafe {
            let _ = SetWindowPos(w.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE);
        }
        let r = w.client_rect();
        self.layout(w, r);
    }

    fn say(&mut self, w: Win, text: &str) {
        self.unload();
        self.content = Content::Info(Card { thumb: None, lines: vec![text.to_string()] });
        w.invalidate();
    }
    fn count_folder(&self, w: Win, path: PathBuf, gen_: u64) {
        let ui = w.handle();
        let current = Arc::clone(&self.generation);
        std::thread::spawn(move || {
            let (mut files, mut dirs, mut bytes) = (0u64, 0u64, 0u64);
            let mut stack = vec![path];
            let start = std::time::Instant::now();
            let mut complete = true;
            while let Some(d) = stack.pop() {
                if current.load(Ordering::Relaxed) != gen_ {
                    return;
                }
                if start.elapsed().as_secs() >= 3 {
                    complete = false;
                    break;
                }
                let Ok(rd) = std::fs::read_dir(&d) else { continue };
                for e in rd.flatten() {
                    let Ok(ft) = e.file_type() else { continue };
                    if ft.is_dir() {
                        dirs += 1;
                        stack.push(e.path());
                    } else {
                        files += 1;
                        bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                    }
                }
            }
            ui.post(MSG_FOLDER, (gen_, files, dirs, bytes, complete));
        });
    }

    fn paint(&self, w: Win, dc: HDC) {
        let b = self.body;
        let pal = theme::palette();
        // SAFETY: GDI drawing; created objects deleted.
        unsafe {
            match &self.content {
                Content::Image(bm) => {
                    let s = (b.w as f64 / bm.w as f64).min(b.h as f64 / bm.h as f64).min(1.0);
                    let (dw, dh) = ((bm.w as f64 * s) as i32, (bm.h as f64 * s) as i32);
                    let (dx, dy) = (b.x + (b.w - dw) / 2, b.y + (b.h - dh) / 2);
                    lbf_ui::picture::keep(dc);
                    SetStretchBltMode(dc, HALFTONE);
                    let _ = SetBrushOrgEx(dc, 0, 0, None);
                    let _ = StretchBlt(dc, dx, dy, dw, dh, Some(bm.dc), 0, 0, bm.w, bm.h, SRCCOPY);
                }
                Content::Info(Card { thumb, lines }) => {
                    let mut y = b.y + b.h / 5;
                    if let Some(t) = thumb.as_ref().and_then(Selected::new) {
                        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
                        if !AlphaBlend(dc, b.x + (b.w - t.w) / 2, y, t.w, t.h, t.dc, 0, 0, t.w, t.h, blend).as_bool() {
                            lbf_ui::picture::keep(dc);
                            let _ = BitBlt(dc, b.x + (b.w - t.w) / 2, y, t.w, t.h, Some(t.dc), 0, 0, SRCCOPY);
                        }
                        y += t.h + w.s(16);
                    }
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, pal.fg);
                    let old = SelectObject(dc, HGDIOBJ(lbf_ui::font::get(w.dpi(), FontKind::Normal).0));
                    for l in lines.iter().filter(|l| !l.is_empty()) {
                        let mut t: Vec<u16> = l.encode_utf16().collect();
                        let mut rc = RECT { left: b.x, top: y, right: b.right(), bottom: y + w.s(24) };
                        DrawTextW(dc, &mut t, &mut rc, DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                        y += w.s(24);
                    }
                    SelectObject(dc, old);
                }
                _ => {}
            }
        }
    }
}

impl Handler for Preview {
    fn on_create(&mut self, w: Win) {
        let name = Ctl::label(w, ID_NAME, "");
        name.set_font_kind(w.dpi(), FontKind::Bold);
        let detail = Ctl::label(w, ID_DETAIL, "");
        detail.set_color(Some(TextColor::Muted));
        let editor = if lbf_editor::register() { Editor::create(w.hwnd, ID_EDITOR) } else { None };
        if let Some(ed) = editor {
            // SAFETY: own child window.
            unsafe {
                let ex = GetWindowLongPtrW(ed.0, GWL_EXSTYLE);
                SetWindowLongPtrW(ed.0, GWL_EXSTYLE, ex & !(WS_EX_LAYOUTRTL.0 as isize));
                let _ = ShowWindow(ed.0, SW_HIDE);
            }
            ed.send(SCI_SETSCROLLWIDTHTRACKING, 1, 0);
        }
        self.ui =
            Some(Ui { name, detail, open: Ctl::button(w, ID_OPEN, &tr("open")), editor, rich: std::cell::OnceCell::new(), list: std::cell::OnceCell::new() });
    }

    fn layout(&mut self, w: Win, client: Rect) {
        let Some(ui) = &self.ui else { return };
        let mut f = Flow::new(client, w.dpi(), 12, 8);
        let lh = f.line_h();
        let ow = ui.open.preferred_width() + f.s(24);
        let rest = f.remaining() - ow - f.gap;
        let nw = (ui.name.preferred_width() + f.s(8)).min(rest / 2);
        f.place(&ui.name, nw, lh);
        f.place(&ui.detail, rest - nw - f.gap, lh);
        f.place(&ui.open, ow, lh);
        f.newline();
        self.body = Rect::new(0, f.y, client.w, (client.h - f.y).max(0));
        if let Some(ed) = ui.editor {
            let b = self.body;
            // SAFETY: own child window.
            unsafe {
                let _ = SetWindowPos(ed.0, None, b.x, b.y, b.w, b.h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        let pad = w.s(12);
        if let Some(r) = ui.rich.get() {
            r.set_rect(Rect::new(pad, self.body.y, (client.w - pad * 2).max(0), (self.body.h - pad).max(0)));
        }
        if let Some(l) = ui.list.get() {
            l.ctl().set_rect(Rect::new(pad, self.body.y, (client.w - pad * 2).max(0), (self.body.h - pad).max(0)));
        }
        if let Content::Hosted(h) = &self.content {
            h.set_rect(self.body_rect());
        }
        w.invalidate();
    }

    fn on_command(&mut self, w: Win, id: u16, _code: u16) {
        match id {
            ID_OPEN => {
                if let Some(p) = self.path.clone() {
                    self.hide(w);
                    if let Err(e) = lbf_win::process::open_with_shell(&p.display().to_string()) {
                        // 1223: the user said no to a question of Windows.
                        if e.code().0 as u32 & 0xFFFF != 1223 {
                            dialogs::message(None, &tr_args("err-read", &[("error", Arg::from(e.message()))]), &tr("app-title"), Icon::Warning);
                        }
                    }
                }
            }
            2 => self.hide(w),
            _ => {}
        }
    }

    fn on_app(&mut self, w: Win, msg: u32, _wparam: WPARAM, lparam: LPARAM) {
        match msg {
            MSG_SHOW => {
                // SAFETY: MSG_SHOW is only posted with a PathBuf.
                let p = unsafe { lbf_ui::post::take::<PathBuf>(lparam) };
                self.show(w, p);
            }
            MSG_HIDE => self.hide(w),
            MSG_LOADED => {
                // SAFETY: MSG_LOADED is only posted with this tuple.
                let (g, l) = unsafe { lbf_ui::post::take::<(u64, Loaded)>(lparam) };
                if g == self.generation.load(Ordering::Relaxed) {
                    self.loaded(w, g, l);
                }
            }
            MSG_HOSTED => {
                // SAFETY: MSG_HOSTED is only posted with this tuple.
                let (g, ok) = unsafe { lbf_ui::post::take::<(u64, bool)>(lparam) };
                if g == self.generation.load(Ordering::Relaxed) {
                    w.kill_timer(TIMER_SILENT);
                    match (&self.content, &self.path) {
                        (Content::Hosted(h), _) if ok => h.set_rect(self.body_rect()),
                        (Content::Hosted(_), Some(p)) => self.start_loading(w, p.clone(), false),
                        _ => {}
                    }
                }
            }
            MSG_FOLDER => {
                // SAFETY: MSG_FOLDER is only posted with this tuple.
                let (g, files, dirs, bytes, complete) = unsafe { lbf_ui::post::take::<(u64, u64, u64, u64, bool)>(lparam) };
                if g == self.generation.load(Ordering::Relaxed)
                    && let Content::Info(Card { lines, .. }) = &mut self.content
                {
                    let count = |id, n: u64| tr_args(id, &[("count", Arg::Int(n as i64))]);
                    let mut s = format!("{} · {} · {}", count("archive-files", files), count("folder-folders", dirs), format_size(bytes));
                    if !complete {
                        s = format!("≥ {s}");
                    }
                    lines.truncate(1);
                    lines.push(s);
                    w.invalidate();
                }
            }
            _ => {}
        }
    }

    fn on_timer(&mut self, w: Win, id: usize) {
        w.kill_timer(id);
        if id == TIMER_BUSY && active() {
            self.say(w, &tr("working"));
            self.appear(w, None);
        } else if id == TIMER_SILENT
            && let (Content::Hosted(_), Some(p)) = (&self.content, &self.path)
        {
            // Its thread is left alone; whatever it still answers is ignored.
            self.start_loading(w, p.clone(), false);
        }
    }

    fn on_message(&mut self, w: Win, msg: u32, _wparam: WPARAM, _lparam: LPARAM) -> Option<LRESULT> {
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: standard paint cycle (background is erased by the default handler).
            unsafe {
                let dc = BeginPaint(w.hwnd, &mut ps);
                self.paint(w, dc);
                let _ = EndPaint(w.hwnd, &ps);
            }
            return Some(LRESULT(0));
        }
        None
    }

    fn on_close(&mut self, w: Win) -> bool {
        self.hide(w);
        false
    }

    fn on_destroy(&mut self, _w: Win) {
        if let Content::Hosted(h) = std::mem::replace(&mut self.content, Content::Empty) {
            h.close_and_wait();
        }
    }
}

/// A shell bitmap selected into a device context for painting.
struct Selected<'a> {
    dc: HDC,
    old: HGDIOBJ,
    w: i32,
    h: i32,
    _bitmap: &'a Thumb,
}

impl Selected<'_> {
    fn new(t: &Thumb) -> Option<Selected<'_>> {
        // SAFETY: the bitmap outlives the device context, which is deleted on drop.
        unsafe {
            let dc = CreateCompatibleDC(None);
            (!dc.is_invalid()).then(|| Selected { dc, old: SelectObject(dc, HGDIOBJ(t.bitmap().0)), w: t.w, h: t.h, _bitmap: t })
        }
    }
}

impl Drop for Selected<'_> {
    fn drop(&mut self) {
        // SAFETY: objects of `new`.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Loads RTF into a RichEdit with EM_STREAMIN (keeps all formatting).
fn set_rtf(rich: Ctl, bg: u32, rtf: &str) {
    use windows::Win32::UI::Controls::RichEdit::{EDITSTREAM, EM_SETBKGNDCOLOR, EM_STREAMIN, SF_RTF};
    struct Src<'a> {
        data: &'a [u8],
        pos: usize,
    }
    unsafe extern "system" fn cb(cookie: usize, buf: *mut u8, cb: i32, pcb: *mut i32) -> u32 {
        // SAFETY: cookie is our Src; buf has room for cb bytes.
        unsafe {
            let s = &mut *(cookie as *mut Src);
            let n = (cb as usize).min(s.data.len() - s.pos);
            std::ptr::copy_nonoverlapping(s.data.as_ptr().add(s.pos), buf, n);
            s.pos += n;
            *pcb = n as i32;
        }
        0
    }
    let mut src = Src { data: rtf.as_bytes(), pos: 0 };
    let mut es = EDITSTREAM { dwCookie: &mut src as *mut _ as usize, dwError: 0, pfnCallback: Some(cb) };
    // SAFETY: messages to our own control; the stream lives for the call.
    unsafe {
        SendMessageW(rich.0, EM_SETBKGNDCOLOR, Some(WPARAM(0)), Some(LPARAM(bg as isize)));
        SendMessageW(rich.0, EM_STREAMIN, Some(WPARAM(SF_RTF as usize)), Some(LPARAM(&mut es as *mut _ as isize)));
    }
}
