# LBF Glance

**Press Space to preview files** in File Explorer or on the desktop — part of [LBF Tools](https://github.com/LBF-Tools).

[فارسی](README.fa.md)

Select a file and press **Space**. Use the **arrow keys** in Explorer to move through files (the preview follows),
**Space** or **Esc** to close, **Enter** to open. Works with Windows 11 Explorer tabs.

| Kind | Preview |
|---|---|
| Images (everything Windows can decode: JPEG, PNG, GIF, WebP, HEIC, RAW, …) | sized to fit, with dimensions |
| Text and code (~60 extensions, plus anything that looks like text) | syntax-highlighted, encoding detected |
| Markdown | rendered safely (headings, emphasis, lists, code, tables, links shown — no HTML, nothing runs); RTL paragraphs for Persian/Arabic |
| Archives (zip, 7z, tar.*, cab, lzh…) | contents with sizes, via LBF Pack's engine |
| PDF, Office documents and other types with an installed *preview handler* | hosted out of process (a crashing handler can't take Glance down) |
| Folders | file and folder count, total size |
| Everything else | large icon/thumbnail, type, size, date |

Resident in the tray; a keyboard hook watches only Space, Esc, Enter and arrow keys while an Explorer file view has
focus (never while renaming or typing in the address/search box). Nothing is logged or sent anywhere.
`lbfglance <file>` previews a file from the command line.

MIT License.
