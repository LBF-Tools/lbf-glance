// SPDX-License-Identifier: MIT
//! Safe Markdown preview: converts Markdown to RTF for a read-only RichEdit. No HTML is
//! rendered or executed (HTML tags are dropped), links are shown, never followed.

fn esc(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\t' => out.push_str("\\tab "),
            c if c.is_ascii_control() => {} // a zero would end the text here
            c if (c as u32) < 128 => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{}?", *u as i16));
                }
            }
        }
    }
}

fn is_rtl(s: &str) -> bool {
    s.chars().find(|c| c.is_alphabetic()).is_some_and(|c| matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF))
}

/// How far the end of a mark is searched: a line of a million unclosed brackets must not take minutes.
const MAX_SPAN: usize = 1000;

/// Inline markup: **bold**, *italic* / _italic_, `code`, [text](url), ![alt](img).
fn inline(s: &str, out: &mut String) {
    inline_chars(&s.chars().collect::<Vec<char>>(), out);
}

fn inline_chars(chars: &[char], out: &mut String) {
    let find = |from: usize, end: &[char]| chars[from.min(chars.len())..].windows(end.len()).take(MAX_SPAN).position(|w| w == end).map(|p| from + p);
    // `snake_case` is a name, not emphasis: an underscore counts only at the edge of a word.
    let word = |i: Option<usize>| i.and_then(|i| chars.get(i)).is_some_and(|c| c.is_alphanumeric());
    let mut i = 0;
    let mut text = String::new();
    let flush = |text: &mut String, out: &mut String| {
        esc(text, out);
        text.clear();
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && chars.get(i + 1).is_some_and(char::is_ascii_punctuation) {
            text.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if (c == '*' || c == '_') && !(c == '_' && word(i.checked_sub(1))) {
            // Two of them: bold; one: italic. The mark is followed by text, not by a space ("2 * 3").
            let n = if chars.get(i + 1) == Some(&c) { 2 } else { 1 };
            let start = i + n;
            if chars.get(start).is_some_and(|x| !x.is_whitespace() && *x != c)
                && let Some(end) = find(start, &[c, c][..n]).filter(|e| c != '_' || !word(Some(e + n)))
            {
                flush(&mut text, out);
                out.push_str(if n == 2 { "{\\b " } else { "{\\i " });
                inline_chars(&chars[start..end], out);
                out.push('}');
                i = end + n;
                continue;
            }
            // Both characters are text, not the second one a new mark.
            text.extend(&chars[i..start]);
            i = start;
            continue;
        }
        if c == '`'
            && let Some(end) = find(i + 1, &['`'])
        {
            flush(&mut text, out);
            out.push_str("{\\f1\\cf3 ");
            esc(&chars[i + 1..end].iter().collect::<String>(), out);
            out.push('}');
            i = end + 1;
            continue;
        }
        if chars[i] == '[' || (chars[i] == '!' && chars.get(i + 1) == Some(&'[')) {
            let start = if chars[i] == '!' { i + 1 } else { i };
            if let Some(close) = find(start, &[']'])
                && chars.get(close + 1) == Some(&'(')
                && let Some(end) = find(close + 2, &[')'])
            {
                flush(&mut text, out);
                let label: String = chars[start + 1..close].iter().collect();
                let url: String = chars[close + 2..end].iter().collect();
                out.push_str("{\\cf4\\ul ");
                inline_chars(&chars[start + 1..close], out);
                out.push('}');
                if !url.starts_with('#') && label != url {
                    out.push_str("{\\cf2  (");
                    esc(&url, out);
                    out.push_str(")}");
                }
                i = end + 1;
                continue;
            }
        }
        // Drop inline HTML tags — but not "a < b", and an address in brackets stays.
        if c == '<'
            && chars.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!'))
            && let Some(end) = find(i, &['>'])
        {
            let inside: String = chars[i + 1..end].iter().collect();
            if !inside.contains(char::is_whitespace) && (inside.contains("://") || inside.contains('@')) {
                text.push_str(&inside);
            }
            i = end + 1;
            continue;
        }
        text.push(c);
        i += 1;
    }
    esc(&text, out);
}

/// Colours as (r, g, b): text, muted, code, link.
pub fn to_rtf(md: &str, colors: [(u8, u8, u8); 4]) -> String {
    let mut out = String::from("{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Segoe UI;}{\\f1 Consolas;}}{\\colortbl;");
    for (r, g, b) in colors {
        out.push_str(&format!("\\red{r}\\green{g}\\blue{b};"));
    }
    out.push_str("}\\fs22\\cf1\n");
    let mut in_code = false;
    for raw in md.lines() {
        let line = raw.trim_end();
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_code = !in_code;
            continue;
        }
        let dir = if is_rtl(t) { "\\rtlpar\\qr" } else { "\\ltrpar\\ql" };
        if in_code {
            out.push_str("\\pard\\ltrpar\\ql\\li360\\f1\\fs20\\cf3 ");
            esc(line, &mut out);
            out.push_str("\\par\\f0\\fs22\\cf1\n");
            continue;
        }
        if t.starts_with('<') && t.ends_with('>') {
            continue; // block HTML (e.g. <div dir="rtl">) is not rendered
        }
        if t.is_empty() {
            out.push_str("\\pard\\par\n");
            continue;
        }
        if t == "---" || t == "***" || t == "___" {
            out.push_str("\\pard\\qc\\cf2 ────────────────────\\cf1\\par\n");
            continue;
        }
        if let Some(level) = (1..=6).find(|n| t.starts_with(&format!("{} ", "#".repeat(*n)))) {
            let size = [40, 32, 28, 24, 22, 22][level - 1];
            out.push_str(&format!("\\pard{dir}\\sb120\\sa60\\b\\fs{size} "));
            inline(t[level + 1..].trim(), &mut out);
            out.push_str("\\b0\\fs22\\par\n");
            continue;
        }
        if let Some(q) = t.strip_prefix("> ").or_else(|| t.strip_prefix('>')) {
            out.push_str(&format!("\\pard{dir}\\li360\\i\\cf2 "));
            inline(q, &mut out);
            out.push_str("\\i0\\cf1\\par\n");
            continue;
        }
        let indent = (line.len() - t.len()) / 2 * 240;
        if let Some(item) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("+ ")) {
            let (mark, item) = match item.strip_prefix("[ ] ").map(|i| ("☐", i)).or_else(|| item.strip_prefix("[x] ").map(|i| ("☑", i))) {
                Some(x) => x,
                None => ("•", item),
            };
            out.push_str(&format!("\\pard{dir}\\li{}\\fi-240 ", 480 + indent));
            esc(mark, &mut out);
            out.push(' ');
            inline(item, &mut out);
            out.push_str("\\par\n");
            continue;
        }
        if let Some(dot) = t.find(". ").filter(|d| *d <= 3 && t[..*d].chars().all(|c| c.is_ascii_digit())) {
            out.push_str(&format!("\\pard{dir}\\li{}\\fi-300 {}. ", 480 + indent, &t[..dot]));
            inline(&t[dot + 2..], &mut out);
            out.push_str("\\par\n");
            continue;
        }
        if t.starts_with('|') {
            // Tables: cells separated by a wide gap (alignment rows skipped).
            if t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
                continue;
            }
            out.push_str(&format!("\\pard{dir} "));
            let cells: Vec<&str> = t.trim_matches('|').split('|').map(str::trim).collect();
            for (i, c) in cells.iter().enumerate() {
                if i > 0 {
                    out.push_str("\\tab ");
                }
                inline(c, &mut out);
            }
            out.push_str("\\par\n");
            continue;
        }
        out.push_str(&format!("\\pard{dir}\\sa80 "));
        inline(t, &mut out);
        out.push_str("\\par\n");
    }
    out.push('}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts() {
        let c = [(0, 0, 0), (100, 100, 100), (150, 0, 0), (0, 0, 200)];
        let r = to_rtf("# Title\n\nSome **bold** and *it* and `code` [site](https://x.y)\n\n- one\n- [x] done\n\n<script>alert(1)</script>\n\n## سلام", c);
        assert!(r.contains("\\b\\fs40 Title"));
        assert!(r.contains("{\\b bold}"));
        assert!(r.contains("{\\i it}"));
        assert!(r.contains("{\\f1\\cf3 code}"));
        assert!(r.contains("https://x.y"));
        assert!(!r.contains("script"));
        assert!(r.contains("\\rtlpar\\qr"));
        assert!(r.contains("\\u9745?")); // ☑
    }

    /// The RTF of one line without the paragraph around it.
    fn one(s: &str) -> String {
        let mut out = String::new();
        inline(s, &mut out);
        out
    }

    #[test]
    fn only_marks_are_marks() {
        assert_eq!(one("call my_file_name(a_b)"), "call my_file_name(a_b)");
        assert_eq!(one("if a < b && c > d"), "if a < b && c > d");
        assert_eq!(one("2 * 3 * 4"), "2 * 3 * 4");
        assert_eq!(one(r"\*not\* \_this\_"), "*not* _this_");
        assert_eq!(one("see <https://x.y/z> or <a@b.c><br/>"), "see https://x.y/z or a@b.c");
        assert_eq!(one("_it_ *it* __b__ **b _i_**"), "{\\i it} {\\i it} {\\b b} {\\b b {\\i i}}");
        assert_eq!(one("a ** b and `x*y*z`"), "a ** b and {\\f1\\cf3 x*y*z}");
        assert_eq!(one("[a_b](u) ![pic](p.png)"), "{\\cf4\\ul a_b}{\\cf2  (u)} {\\cf4\\ul pic}{\\cf2  (p.png)}");
        assert_eq!(one("a\0b\tc"), "ab\\tab c");
    }

    #[test]
    fn strange_files_are_quick() {
        let c = [(0, 0, 0); 4];
        let t = std::time::Instant::now();
        for s in ["*", "_", "**a", "[", "[a](", "<", "<a", "`", "*_", "!["] {
            let _ = to_rtf(&s.repeat(50_000 / s.len()), c);
        }
        assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
    }
}
