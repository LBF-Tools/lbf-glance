// SPDX-License-Identifier: MIT
//! Reads what the preview shows, on a thread of its own: a large picture, a slow network drive or a huge archive must not
//! stop the window.

use lbf_i18n::{Arg, format_size, num, tr, tr_args};
use lbf_shell::preview::handler_for;
use std::io::Read;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{FILETIME, SIZE, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetObjectW, HBITMAP, HGDIOBJ};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SIIGBF_BIGGERSIZEOK,
    SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::core::{GUID, PCWSTR};

const ARCHIVE_EXTS: &[&str] = &["zip", "7z", "tar", "gz", "tgz", "xz", "txz", "zst", "cab", "lzh", "lha"];
/// More of a text is not shown.
const MAX_TEXT: u64 = 4 << 20;
/// Longer lines are broken: the editor measures a whole line before it can draw the first letter.
const MAX_LINE: usize = 20_000;
const MAX_ROWS: usize = 5000;
/// The list of contents of a compressed .tar is found only by unpacking all of it.
const MAX_COMPRESSED_TAR: u64 = 300 << 20;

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

/// A bitmap of the shell that belongs to us.
pub struct Thumb {
    handle: isize,
    pub w: i32,
    pub h: i32,
}

impl Thumb {
    fn new(b: HBITMAP) -> Thumb {
        let mut info = BITMAP::default();
        // SAFETY: querying a bitmap we own.
        unsafe { GetObjectW(HGDIOBJ(b.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut info as *mut _ as *mut _)) };
        Thumb { handle: b.0 as isize, w: info.bmWidth, h: info.bmHeight.abs() }
    }

    pub fn bitmap(&self) -> HBITMAP {
        HBITMAP(self.handle as *mut _)
    }
}

impl Drop for Thumb {
    fn drop(&mut self) {
        // SAFETY: our bitmap.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.bitmap().0));
        }
    }
}

/// Name, size and packed size.
pub type Row = [String; 3];

pub enum Body {
    /// Opaque BGRA pixels, top row first.
    Image {
        bgra: Vec<u8>,
        w: i32,
        h: i32,
    },
    Text(String),
    /// Markdown, turned into RTF.
    Rich(String),
    Archive(Vec<Row>),
    /// An installed preview handler. If it does not work: again without [`Options::handlers`].
    Handler(GUID),
    /// Files and folders in it are still to be counted.
    Folder(Card),
    Card(Card),
}

/// What is shown of files without a preview.
pub struct Card {
    pub thumb: Option<Thumb>,
    pub lines: Vec<String>,
}

pub struct Loaded {
    pub path: PathBuf,
    /// Shown beside the name.
    pub detail: Vec<String>,
    pub body: Body,
}

/// What the loader has to know about the window.
pub struct Options {
    /// The longer side of the screen.
    pub side: u32,
    pub thumb: i32,
    /// Red, green, blue.
    pub bg: (u8, u8, u8),
    /// Text, weaker text, code, links.
    pub markdown: [(u8, u8, u8); 4],
    pub handlers: bool,
}

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// The start of a file: `Some(true)` text, `Some(false)` certainly not, None: hard to say (an old encoding, perhaps).
fn is_text(head: &[u8]) -> Option<bool> {
    if head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) || head.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Some(true);
    }
    if head.contains(&0) {
        // UTF-16 without a mark has a zero in every other byte.
        let zeros = |odd: usize| head.iter().skip(odd).step_by(2).filter(|b| **b == 0).count() * 10;
        let pairs = head.len() / 2;
        let utf16 = (zeros(1) > pairs * 7 && zeros(0) < pairs) || (zeros(0) > pairs * 7 && zeros(1) < pairs);
        return Some(utf16);
    }
    let valid = match std::str::from_utf8(head) {
        Ok(s) => s,
        // Only the last letter is cut in two.
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&head[..e.valid_up_to()]).unwrap_or_default(),
        Err(_) => return None,
    };
    (!valid.is_empty() && valid.chars().all(|c| !c.is_control() || c.is_whitespace())).then_some(true)
}

/// Removes half a letter at the end of a text that was cut off (a single wrong byte would make all of it "not UTF-8").
fn trim_partial(bytes: &mut Vec<u8>) {
    if let Err(e) = std::str::from_utf8(bytes)
        && e.error_len().is_none()
    {
        bytes.truncate(e.valid_up_to());
    }
}

/// Breaks very long lines (a whole program or data file is often one line).
fn break_lines(text: &str) -> std::borrow::Cow<'_, str> {
    if text.lines().all(|l| l.len() <= MAX_LINE) {
        return text.into();
    }
    let mut out = String::with_capacity(text.len() + text.len() / MAX_LINE + 1);
    for line in text.split_inclusive('\n') {
        let mut rest = line;
        while rest.trim_end_matches(['\r', '\n']).len() > MAX_LINE {
            let mut cut = rest.floor_char_boundary(MAX_LINE);
            // Between two values rather than inside of one, which would confuse the colours.
            let near = rest.floor_char_boundary(cut - 1000);
            if let Some(i) = rest[near..cut].rfind([',', ';', '>', ' ']) {
                cut = near + i + 1;
            }
            out.push_str(&rest[..cut]);
            out.push('\n');
            rest = &rest[cut..];
        }
        out.push_str(rest);
    }
    out.into()
}

/// Why a file cannot be read, in the language of the program.
fn io_text(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(32 | 33) => tr("err-in-use"),
        Some(5) => tr("err-denied"),
        Some(2 | 3 | 53 | 67) => tr("err-gone"),
        _ => tr_args("err-read", &[("error", Arg::from(e.to_string()))]),
    }
}

fn modified_text(m: &std::fs::Metadata) -> Option<String> {
    use std::os::windows::fs::MetadataExt;
    let t = m.last_write_time();
    let ft = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let (mut utc, mut st) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    // SAFETY: plain conversions between structures; the date is the one of this place, not of London.
    unsafe { FileTimeToSystemTime(&ft, &mut utc).and_then(|_| SystemTimeToTzSpecificLocalTime(None, &utc, &mut st)).ok()? };
    Some(if lbf_i18n::lang() == "fa" {
        let d = lbf_calendar::jdn_to_jalali(lbf_calendar::gregorian_to_jdn(lbf_calendar::Date::new(st.wYear as i64, st.wMonth as u32, st.wDay as u32)));
        num(format!("{}/{:02}/{:02}", d.year, d.month, d.day))
    } else {
        format!("{}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay)
    })
}

fn type_name(p: &Path) -> String {
    let wp = lbf_win::wide::wide_path(p);
    let mut info = SHFILEINFOW::default();
    // SAFETY: valid path buffer and output struct.
    unsafe {
        SHGetFileInfoW(
            PCWSTR(wp.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0x80),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
    }
    lbf_win::from_wide(&info.szTypeName)
}

fn thumbnail(p: &Path, size: i32) -> Option<Thumb> {
    let wp = lbf_win::wide::wide_path(p);
    // SAFETY: shell item and image factory calls with valid arguments; the HBITMAP is owned by the returned Thumb.
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wp.as_ptr()), None).ok()?;
        let sz = SIZE { cx: size, cy: size };
        f.GetImage(sz, SIIGBF_RESIZETOFIT).or_else(|_| f.GetImage(sz, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)).ok().map(Thumb::new)
    }
}

/// Reads at most `max` bytes.
fn read_start(p: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    let mut v = Vec::new();
    std::fs::File::open(p)?.take(max).read_to_end(&mut v)?;
    Ok(v)
}

/// Lays premultiplied pixels over the colour of the window.
fn on_background(px: &mut [u8], (r, g, b): (u8, u8, u8)) {
    for p in px.as_chunks_mut::<4>().0 {
        let inv = 255 - p[3] as u32;
        for (c, back) in p.iter_mut().zip([b, g, r]) {
            *c = (*c as u32 + back as u32 * inv / 255).min(255) as u8;
        }
        p[3] = 255;
    }
}

fn archive(p: &Path, detail: &mut Vec<String>) -> Result<Body, String> {
    use lbf_archive::{Error, Format};
    if matches!(lbf_archive::detect(p), Some(Format::TarGz | Format::TarXz | Format::TarZst))
        && std::fs::metadata(p).is_ok_and(|m| m.len() > MAX_COMPRESSED_TAR)
    {
        return Err(tr("archive-too-large"));
    }
    let entries = lbf_archive::list(p, None).map_err(|e| match e {
        Error::NeedPassword | Error::WrongPassword => tr("archive-password"),
        _ => tr("err-archive"),
    })?;
    let files = entries.iter().filter(|e| !e.is_dir).count();
    // The sizes are only what the archive claims.
    let total = entries.iter().fold(0u64, |s, e| s.saturating_add(e.size));
    // A single packed file (.gz) does not say how large it was.
    let unknown = |size: u64, packed: u64| size == 0 && packed > 0;
    let size = |n: u64| if n > 0 { format_size(n) } else { String::new() };
    let mut rows: Vec<Row> = entries
        .iter()
        .take(MAX_ROWS)
        .map(|e| {
            let s = if e.is_dir || unknown(e.size, e.packed) { String::new() } else { format_size(e.size) };
            [lbf_i18n::ltr(&e.name), s, if e.is_dir { String::new() } else { size(e.packed) }]
        })
        .collect();
    if entries.len() > MAX_ROWS {
        rows.push([tr_args("archive-more", &[("count", Arg::from(entries.len() - MAX_ROWS))]), String::new(), String::new()]);
    }
    let count = tr_args("archive-files", &[("count", Arg::from(files))]);
    detail.push(if unknown(total, entries.iter().fold(0, |s, e| s.saturating_add(e.packed))) { count } else { format!("{count} · {}", format_size(total)) });
    Ok(Body::Archive(rows))
}

pub fn load(path: PathBuf, o: &Options) -> Loaded {
    let mut detail = Vec::new();
    let card = |line: Option<String>| Card { thumb: thumbnail(&path, o.thumb), lines: [Some(type_name(&path)), line].into_iter().flatten().collect() };
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => return Loaded { body: Body::Card(card(Some(io_text(&e)))), detail, path },
    };
    if meta.is_dir() {
        detail.extend(modified_text(&meta));
        let body = Body::Folder(Card { thumb: thumbnail(&path, o.thumb / 2), lines: vec![tr("kind-folder"), tr("folder-counting")] });
        return Loaded { path, detail, body };
    }
    let ext = ext_of(&path);
    let known_text = TEXT_EXTS.contains(&ext.as_str());
    let mut body = None;
    let head = read_start(&path, 4096);
    if let Err(e) = &head {
        body = Some(Body::Card(card(Some(io_text(e)))));
    } else if lbf_imaging::is_image(&path) {
        body = Some(match lbf_imaging::decode(&path, o.side) {
            Ok(img) => {
                detail.push(lbf_i18n::ltr(&format!("{} × {}", num(img.orig_width), num(img.orig_height))));
                let mut bgra = img.pixels;
                on_background(&mut bgra, o.bg);
                Body::Image { bgra, w: img.width as i32, h: img.height as i32 }
            }
            Err(_) => Body::Card(card(Some(tr("err-picture")))),
        });
    } else if ARCHIVE_EXTS.contains(&ext.as_str()) {
        body = Some(archive(&path, &mut detail).unwrap_or_else(|e| Body::Card(card(Some(e)))));
    }
    let head = head.unwrap_or_default();
    if body.is_none() && known_text && head.is_empty() {
        body = Some(Body::Card(card(Some(tr("empty-file")))));
    }
    // A name like ".ts" may also belong to a video.
    let handler = if known_text { None } else { handler_for(&path) };
    let text = body.is_none() && if known_text { is_text(&head) != Some(false) } else { handler.is_none() && is_text(&head) == Some(true) };
    if text {
        body = Some(match read_start(&path, MAX_TEXT) {
            Ok(mut bytes) => {
                let cut = meta.len() > MAX_TEXT;
                if cut {
                    trim_partial(&mut bytes);
                }
                let (mut text, enc) = lbf_text::encoding::decode(&bytes);
                if cut {
                    text.push_str("\n…");
                    detail.push(tr_args("only-start", &[("size", Arg::from(format_size(MAX_TEXT)))]));
                }
                if matches!(ext.as_str(), "md" | "markdown") {
                    detail.push("Markdown".into());
                    Body::Rich(crate::markdown::to_rtf(&text, o.markdown))
                } else {
                    detail.push(lbf_i18n::ltr(&enc.label()));
                    let lang = lbf_editor::languages::for_path(&path);
                    if lang.lexer.is_some() {
                        detail.push(lang.name.to_string());
                    }
                    Body::Text(break_lines(&text).into_owned())
                }
            }
            Err(e) => Body::Card(card(Some(io_text(&e)))),
        });
    }
    let body = body.unwrap_or_else(|| match handler_for(&path) {
        Some(h) if o.handlers => Body::Handler(h),
        _ => Body::Card(card(None)),
    });
    detail.push(format_size(meta.len()));
    detail.extend(modified_text(&meta));
    Loaded { path, detail, body }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lbf-glance-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn options() -> Options {
        Options { side: 1000, thumb: 64, bg: (255, 255, 255), markdown: [(0, 0, 0); 4], handlers: true }
    }

    fn preview(p: &Path) -> Loaded {
        let _com = lbf_win::com::ComGuard::sta();
        load(p.to_path_buf(), &options())
    }

    #[test]
    fn text_without_a_known_name() {
        // Every length: the 4096th byte is often in the middle of a Persian letter.
        let long = "سلام دنیا ".repeat(1000);
        for n in 4090..4100 {
            assert_eq!(is_text(&long.as_bytes()[..n]), Some(true), "{n}");
        }
        assert_eq!(is_text(b"MZ\x90\0\x03\0\0\0"), Some(false));
        assert_eq!(is_text(b"h\0e\0l\0l\0o\0"), Some(true));
        assert_eq!(is_text(b"\xE3\xE4 abc \xC7"), None);
        assert_eq!(is_text(b""), None);
        assert_eq!(is_text(b"\x01\x02\x03abc"), None);
        // Start of an MPEG video, which shares ".ts" with TypeScript.
        let mut ts = vec![0x47, 0x40, 0x00, 0x10, 0x00];
        ts.resize(188, 0xFF);
        assert_eq!(is_text(&ts), Some(false));
    }

    #[test]
    fn huge_texts_show_their_start() {
        let d = dir("huge");
        let f = d.join("big.log");
        // One byte moves the cut into a letter.
        let mut t = String::from("a");
        while t.len() < MAX_TEXT as usize + 100_000 {
            t.push_str("یادداشت روزانه\n");
        }
        std::fs::write(&f, &t).unwrap();
        let l = preview(&f);
        let Body::Text(shown) = l.body else { panic!("not shown as text") };
        assert!(shown.starts_with("aیادداشت روزانه\n") && shown.ends_with('…') && shown.len() <= MAX_TEXT as usize + 10);
        assert!(l.detail.iter().any(|d| d.contains("UTF-8")), "{:?}", l.detail);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn long_lines_are_broken() {
        assert_eq!(break_lines("a\nb\r\n"), "a\nb\r\n");
        let one = "س".repeat(MAX_LINE * 2);
        let b = break_lines(&one);
        assert!(b.lines().all(|l| l.len() <= MAX_LINE + 4) && b.replace('\n', "") == one);
        let exact = format!("{}\r\nx", "y".repeat(MAX_LINE + 1));
        assert_eq!(break_lines(&exact), format!("{}\ny\r\nx", "y".repeat(MAX_LINE)));
        let json = "{\"id\":1},".repeat(MAX_LINE);
        assert!(break_lines(&json).lines().all(|l| l.starts_with('{') && l.ends_with(',')));
    }

    #[test]
    fn files_in_use_and_missing_ones_say_so() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = dir("locked");
        for name in ["a.txt", "a.png", "a.zip", "a.md"] {
            let f = d.join(name);
            std::fs::write(&f, "text").unwrap();
            let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&f).unwrap();
            let Body::Card(c) = preview(&f).body else { panic!("{name} looks as if it could be read") };
            assert_eq!(c.lines.last(), Some(&tr("err-in-use")), "{name}");
            drop(lock);
        }
        let Body::Card(c) = preview(&d.join("gone.txt")).body else { panic!() };
        assert_eq!(c.lines.last(), Some(&tr("err-gone")));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn damaged_files_get_a_card() {
        let d = dir("damaged");
        std::fs::write(d.join("a.png"), b"\x89PNG\r\n\x1a\nnothing").unwrap();
        std::fs::write(d.join("a.zip"), b"PK\x03\x04nothing").unwrap();
        std::fs::write(d.join("b.7z"), b"").unwrap();
        std::fs::write(d.join("empty.txt"), b"").unwrap();
        for (name, line) in [("a.png", "err-picture"), ("a.zip", "err-archive"), ("b.7z", "err-archive"), ("empty.txt", "empty-file")] {
            let Body::Card(c) = preview(&d.join(name)).body else { panic!("{name}") };
            assert_eq!(c.lines.last(), Some(&tr(line)), "{name}");
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn previewed_files_are_free() {
        let d = dir("free");
        let png = lbf_imaging::encode_png(2, 1, &[0, 0, 255, 255, 0, 0, 0, 255]).ok();
        std::fs::write(d.join("a.txt"), "text").unwrap();
        std::fs::write(d.join("a.md"), "# text").unwrap();
        std::fs::write(d.join("b"), "no extension").unwrap();
        if let Some(p) = png {
            std::fs::write(d.join("a.png"), p).unwrap();
        }
        let shown: Vec<Loaded> = std::fs::read_dir(&d).unwrap().map(|e| preview(&e.unwrap().path())).collect();
        assert!(shown.iter().all(|l| !matches!(l.body, Body::Card(_))));
        for l in &shown {
            std::fs::rename(&l.path, l.path.with_extension("renamed")).unwrap();
            std::fs::remove_file(l.path.with_extension("renamed")).unwrap();
        }
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn long_paths() {
        let d = dir("long");
        let mut deep = PathBuf::from(format!(r"\\?\{}", d.display()));
        for _ in 0..12 {
            deep.push("a folder with a rather long name");
        }
        std::fs::create_dir_all(&deep).unwrap();
        let f = deep.join("متن.txt");
        std::fs::write(&f, "سلام").unwrap();
        let plain = PathBuf::from(f.to_str().unwrap().trim_start_matches(r"\\?\"));
        let Body::Text(t) = preview(&plain).body else { panic!() };
        assert_eq!(t, "سلام");
        std::fs::remove_dir_all(format!(r"\\?\{}", d.display())).unwrap();
    }

    #[test]
    fn transparent_pictures_lie_on_the_background() {
        let mut px = [0, 0, 0, 0, 10, 20, 30, 255, 100, 100, 100, 128];
        on_background(&mut px, (32, 64, 255));
        assert_eq!(px[..8], [255, 64, 32, 255, 10, 20, 30, 255]);
        assert_eq!(px[8..], [227, 131, 115, 255]);
    }
}
