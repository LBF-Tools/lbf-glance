# LBF Glance

**Press Space to preview files** in File Explorer or on the desktop — part of [LBF Tools](https://github.com/LBF-Tools).

[فارسی](README.fa.md)

Select a file and press **Space**. Use the **arrow keys** in Explorer to move through files (the preview follows the
selection, also with the mouse),
**Space** or **Esc** to close, **Enter** to open. Works with Windows 11 Explorer tabs.

| Kind | Preview |
|---|---|
| Images (everything Windows can decode: JPEG, PNG, GIF, WebP, HEIC, RAW, …) | sized to fit, with dimensions |
| Text and code (~60 extensions, plus anything that looks like text) | syntax-highlighted, encoding detected |
| Markdown | rendered safely (headings, emphasis, lists, code, tables, links shown — no HTML, nothing runs); RTL paragraphs for Persian/Arabic |
| Archives (zip, 7z, tar.*, cab, lzh…) | contents with sizes (the first 5,000 entries), via LBF Pack's engine |
| PDF, Office documents and other types with an installed *preview handler* | hosted out of process (a crashing handler can't take Glance down) |
| Folders | file and folder count, total size |
| Everything else | large icon/thumbnail, type, size, date |

Of very large texts the first 4 MB are shown. Files are read in the background, and the previewed file can be renamed,
moved or deleted; nothing in it is executed.

Resident in the tray; a keyboard hook acts only on Space, Esc, Enter and the arrow keys while an Explorer file view has
focus (never while renaming or typing in the address/search box) and takes no key away. A space right after a letter or
digit belongs to a name typed to find a file, so for all other keys it remembers when, not what, was typed. Nothing is
logged or sent anywhere. `lbfglance <file>` previews a file from the command line.

## Install

Portable: download the zip from [Releases](https://github.com/LBF-Tools/lbf-glance/releases), extract it anywhere and run
`lbfglance.exe`. The program is not signed yet, so Windows SmartScreen may warn on first start; `SHA256SUMS` on the release
page lets you check the download.

## Uninstall

1. Right-click the tray icon, untick **Start with Windows** if it is ticked, then choose **Exit**.
2. Delete the folder you extracted it to.
3. To delete your settings and data too, delete `%APPDATA%\LBF\glance` and `%LOCALAPPDATA%\LBF\glance`, as far as they exist.

With a file named `portable` next to the program, its data is in the `data` folder there instead. Preferences shared by all LBF
tools are in `%APPDATA%\LBF\common.toml`.

[Code signing policy](https://github.com/LBF-Tools/.github/blob/main/CODE_SIGNING.md) · [Privacy](https://github.com/LBF-Tools/.github/blob/main/PRIVACY.md)

MIT License.
