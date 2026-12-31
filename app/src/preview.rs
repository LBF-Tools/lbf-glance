// SPDX-License-Identifier: MIT
//! The preview window: images, text/code, folders, installed preview handlers, file info.

use lbf_editor::{Editor, languages, msg::*, style};
use lbf_i18n::{Arg, format_size, num, tr, tr_args};
use lbf_shell::preview::{self as handler, Hosted};
use lbf_ui::font::FontKind;
use lbf_ui::layout::Rect;
use lbf_ui::theme::TextColor;
use lbf_ui::window::{self, WindowSpec};
use lbf_ui::{Ctl, Flow, Handler, Win};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SIIGBF_BIGGERSIZEOK,
    SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS: &str = "LBF.Glance.Preview";
pub const MSG_SHOW: u32 = lbf_ui::WM_TOOL + 20;
pub const MSG_HIDE: u32 = lbf_ui::WM_TOOL + 21;
const MSG_FOLDER: u32 = lbf_ui::WM_TOOL + 22;

const ID_NAME: u16 = 100;
const ID_DETAIL: u16 = 101;
const ID_OPEN: u16 = 102;
const ID_EDITOR: u16 = 103;
const ID_RICH: u16 = 104;
const ID_LIST: u16 = 105;
const ARCHIVE_EXTS: &[&str] = &["zip", "7z", "tar", "gz", "tgz", "xz", "txz", "zst", "cab", "lzh", "lha"];
const MAX_TEXT: u64 = 8 << 20;

const TEXT_EXTS: &[&str] = &[
    "txt",
    "log",
    "md",
    "markdown",
    "csv",
    "tsv",
    "json",
    "jsonc",
    "xml",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "rs",
    "c",
    "h",
    "cpp",
    "hpp",
    "cc",
    "cs",
    "java",
    "kt",
    "go",
    "py",
    "rb",
    "php",
    "js",
    "mjs",
    "ts",
    "tsx",
    "jsx",
    "css",
    "scss",
    "html",
    "htm",
    "sql",
    "sh",
    "bash",
    "ps1",
    "psm1",
    "bat",
    "cmd",
    "reg",
    "lua",
    "swift",
    "srt",
    "vtt",
    "gitignore",
    "editorconfig",
    "props",
    "csproj",
    "sln",
    "ftl",
    "lock",
];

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

fn wrap_hbitmap(bmp: HBITMAP) -> Option<Bitmap> {
    let mut info = BITMAP::default();
    // SAFETY: querying and selecting a bitmap we own.
    unsafe {
        GetObjectW(HGDIOBJ(bmp.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as *mut _));
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, HGDIOBJ(bmp.0));
        Some(Bitmap { dc, bmp, old, w: info.bmWidth, h: info.bmHeight.abs() })
    }
}

enum Content {
    Empty,
    Image(Bitmap),
    Text,
    Markdown,
    Archive,
    Hosted(Hosted),
    Info { thumb: Option<Bitmap>, lines: Vec<String> },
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

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

fn looks_text(p: &Path) -> bool {
    if TEXT_EXTS.contains(&ext_of(p).as_str()) {
        return true;
    }
    let Ok(mut f) = std::fs::File::open(p) else { return false };
    let mut buf = [0u8; 4096];
    let n = std::io::Read::read(&mut f, &mut buf).unwrap_or(0);
    let b = &buf[..n];
    if b.starts_with(&[0xFF, 0xFE]) || b.starts_with(&[0xFE, 0xFF]) || b.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return true;
    }
    n > 0 && !b.contains(&0) && std::str::from_utf8(b).is_ok_and(|s| s.chars().all(|c| !c.is_control() || c.is_whitespace()))
}

fn modified_text(p: &Path) -> Option<String> {
    let t = std::fs::metadata(p).ok()?.modified().ok()?;
    let secs = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    let jdn = 2_440_588 + secs.div_euclid(86_400);
    Some(if lbf_i18n::lang() == "fa" {
        let d = lbf_calendar::jdn_to_jalali(jdn);
        num(format!("{}/{:02}/{:02}", d.year, d.month, d.day))
    } else {
        let d = lbf_calendar::jdn_to_gregorian(jdn);
        format!("{}-{:02}-{:02}", d.year, d.month, d.day)
    })
}

fn type_name(p: &Path) -> String {
    let wp = lbf_win::wide::wide_path(p);
    let mut info = SHFILEINFOW::default();
    // SAFETY: valid path buffer and output struct.
    unsafe {
        SHGetFileInfoW(
            windows::core::PCWSTR(wp.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0x80),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
    }
    lbf_win::from_wide(&info.szTypeName)
}

fn thumbnail(p: &Path, size: i32) -> Option<Bitmap> {
    let wp = lbf_win::wide::wide_path(p);
    // SAFETY: shell item and image factory calls with valid arguments; the HBITMAP is owned by the returned Bitmap.
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(windows::core::PCWSTR(wp.as_ptr()), None).ok()?;
        let sz = SIZE { cx: size, cy: size };
        let bmp = f.GetImage(sz, SIIGBF_RESIZETOFIT).or_else(|_| f.GetImage(sz, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)).ok()?;
        wrap_hbitmap(bmp)
    }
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
        // Shell parsing APIs reject forward slashes.
        let path = PathBuf::from(path.to_string_lossy().replace('/', "\\"));
        self.unload();
        let gen_ = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        w.set_title(&format!("{name} — {}", tr("app-title")));
        let ui = self.ui();
        ui.name.set_text(&name);
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let mut detail = Vec::new();
        let mut image_size = None;
        // Place the window before rendering so content can use the final size.
        let (cx, cy) = window::cursor_pos();
        let area = window::work_area_at(cx, cy);
        if path.is_dir() {
            self.content = Content::Info { thumb: thumbnail(&path, w.s(128)), lines: vec![tr("kind-folder"), tr("folder-counting")] };
            self.count_folder(w, path.clone(), gen_);
        } else if lbf_imaging::is_image(&path) {
            match lbf_imaging::decode(&path, area.w.max(area.h) as u32) {
                Ok(img) => {
                    detail.push(lbf_i18n::ltr(&format!("{} × {}", num(img.orig_width), num(img.orig_height))));
                    image_size = Some((img.width as i32, img.height as i32));
                    // Composite premultiplied pixels over the window background.
                    let bg = lbf_ui::theme::palette().bg.0;
                    let (br, bgc, bb) = (bg & 0xFF, (bg >> 8) & 0xFF, (bg >> 16) & 0xFF);
                    let mut px = img.pixels;
                    for p in px.as_chunks_mut::<4>().0 {
                        let inv = 255 - p[3] as u32;
                        p[0] = (p[0] as u32 + bb * inv / 255) as u8;
                        p[1] = (p[1] as u32 + bgc * inv / 255) as u8;
                        p[2] = (p[2] as u32 + br * inv / 255) as u8;
                        p[3] = 255;
                    }
                    if let Some(b) = bitmap_from(&px, img.width as i32, img.height as i32) {
                        self.content = Content::Image(b);
                    }
                }
                Err(e) => self.content = Content::Info { thumb: thumbnail(&path, w.s(256)), lines: vec![type_name(&path), e] },
            }
        } else if matches!(ext_of(&path).as_str(), "md" | "markdown") && size <= MAX_TEXT {
            let bytes = std::fs::read(&path).unwrap_or_default();
            let (text, _) = lbf_text::encoding::decode(&bytes);
            let pal = lbf_ui::theme::palette();
            let rgb = |c: u32| ((c & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, ((c >> 16) & 0xFF) as u8);
            let code = if lbf_ui::theme::is_dark() { (230, 160, 110) } else { (163, 21, 21) };
            let rtf = crate::markdown::to_rtf(&text, [rgb(pal.fg.0), rgb(pal.muted.0), code, rgb(pal.accent.0)]);
            let rich = ui.rich(w);
            set_rtf(rich, pal.bg.0, &rtf);
            rich.show(true);
            detail.push("Markdown".into());
            self.content = Content::Markdown;
        } else if ARCHIVE_EXTS.contains(&ext_of(&path).as_str()) && lbf_archive::detect(&path).is_some() {
            match lbf_archive::list(&path, None) {
                Ok(entries) => {
                    let files = entries.iter().filter(|e| !e.is_dir).count();
                    let total: u64 = entries.iter().map(|e| e.size).sum();
                    for e in entries.iter().take(5000) {
                        let s = if e.is_dir { String::new() } else { format_size(e.size) };
                        let p = if e.packed > 0 && !e.is_dir { format_size(e.packed) } else { String::new() };
                        ui.list(w).push_row(&[&lbf_i18n::ltr(&e.name), &s, &p]);
                    }
                    ui.list(w).ctl().show(true);
                    detail.push(tr_args("archive-summary", &[("files", Arg::Str(num(files))), ("size", Arg::from(format_size(total)))]));
                    self.content = Content::Archive;
                }
                Err(e) => self.content = Content::Info { thumb: thumbnail(&path, w.s(256)), lines: vec![type_name(&path), e.to_string()] },
            }
        } else if size <= MAX_TEXT * 4 && (TEXT_EXTS.contains(&ext_of(&path).as_str()) || (handler::handler_for(&path).is_none() && looks_text(&path))) {
            let mut bytes = Vec::new();
            if let Ok(f) = std::fs::File::open(&path) {
                let _ = std::io::Read::read_to_end(&mut std::io::Read::take(f, MAX_TEXT), &mut bytes);
            }
            let (mut text, enc) = lbf_text::encoding::decode(&bytes);
            if size > MAX_TEXT {
                text.push_str("\n…");
            }
            detail.push(enc.label().to_string());
            if let Some(ed) = ui.editor {
                let lang = languages::for_path(&path);
                style::apply(ed, lang, lbf_ui::theme::is_dark(), "Consolas", 10);
                ed.send(SCI_SETREADONLY, 0, 0);
                ed.set_text(&text);
                ed.send(SCI_SETREADONLY, 1, 0);
                ed.send(SCI_EMPTYUNDOBUFFER, 0, 0);
                if lang.lexer.is_some() {
                    detail.push(lang.name.to_string());
                }
                // SAFETY: own child window.
                unsafe {
                    let _ = ShowWindow(ed.0, SW_SHOWNA);
                }
                self.content = Content::Text;
            }
        }
        // Anything else: an installed preview handler or the info card (decided after layout below).
        if !path.is_dir() {
            detail.push(format_size(size));
        }
        if let Some(m) = modified_text(&path) {
            detail.push(m);
        }
        self.ui().detail.set_text(&detail.join("  ·  "));
        // Size: images fit their aspect; everything else gets a document-sized window.
        let (mut ww, mut wh) = (area.w * 55 / 100, area.h * 70 / 100);
        if let Some((iw, ih)) = image_size {
            let header = w.s(52);
            let s = ((area.w * 80 / 100) as f64 / iw as f64).min(((area.h * 80 / 100 - header) as f64) / ih as f64).min(1.0);
            ww = ((iw as f64 * s) as i32).max(w.s(360));
            wh = (ih as f64 * s) as i32 + header + w.s(40);
        }
        if !w.is_visible() {
            w.set_bounds(Rect::new(area.x + (area.w - ww) / 2, area.y + (area.h - wh) / 2, ww, wh));
        }
        self.path = Some(path.clone());
        // SAFETY: show on top without stealing focus from Explorer (arrow keys keep working there).
        unsafe {
            let _ = SetWindowPos(w.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE);
        }
        let r = w.client_rect();
        self.layout(w, r);
        // Preview handlers need the final body rectangle.
        if matches!(self.content, Content::Empty) {
            if let Some(clsid) = handler::handler_for(&path)
                && let Some(h) = Hosted::open(&clsid, &path, w.hwnd, self.body_rect())
            {
                self.content = Content::Hosted(h);
            }
            if matches!(self.content, Content::Empty) {
                self.content = Content::Info { thumb: thumbnail(&path, w.s(256)), lines: vec![type_name(&path)] };
            }
        }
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
        let pal = lbf_ui::theme::palette();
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
                Content::Info { thumb, lines } => {
                    let mut y = b.y + b.h / 5;
                    if let Some(t) = thumb {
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
            let _ = COLORREF(0);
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
                    let _ = lbf_win::process::open_with_shell(&p.display().to_string());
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
            MSG_FOLDER => {
                // SAFETY: MSG_FOLDER is only posted with this tuple.
                let (g, files, dirs, bytes, complete) = unsafe { lbf_ui::post::take::<(u64, u64, u64, u64, bool)>(lparam) };
                if g == self.generation.load(Ordering::Relaxed)
                    && let Content::Info { lines, .. } = &mut self.content
                {
                    let mut s = tr_args(
                        "folder-summary",
                        &[("files", Arg::Str(num(files))), ("folders", Arg::Str(num(dirs))), ("size", Arg::from(format_size(bytes)))],
                    );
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
        self.unload();
    }
}

pub fn visible(h: HWND) -> bool {
    // SAFETY: plain query.
    unsafe { IsWindowVisible(h).as_bool() }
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
