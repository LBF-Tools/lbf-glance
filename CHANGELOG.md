# Changelog

## 0.1.0 — unreleased

- Space in Explorer (incl. Windows 11 tabs) and on the desktop previews the selection; arrow keys follow, Esc/Space/Enter close.
- Renderers: WIC images, Scintilla text/code with encoding detection, out-of-process shell preview handlers (PDF, Office…), folder summary, icon/info card.
- Tray icon, start with Windows, English and Persian UI.
- Markdown preview (safe Markdown→RTF in a read-only RichEdit, RTL-aware) and archive contents (lbf-archive).
- Persian UI: pictures were shown as a mirror image.
- Checked before the first release (2027-01-01), fixed:
  - while a large picture or archive was read (3 seconds for a zip with 12,000 files), every key press in every program had
    to wait: the keyboard hook has its own thread now, and files are read in the background;
  - a preview handler that hangs no longer blocks the window, handlers are only used in a process of their own, and they get
    a copy of the file, so that it can be renamed or deleted meanwhile;
  - a space in a name typed to find a file opened the preview, and holding the space bar made it flicker;
  - the preview did not follow when Explorer was slow or the selection was changed with the mouse or by typing;
  - files in use looked like empty files; damaged pictures and archives gave English messages in Persian;
  - texts cut at their maximum size were shown with a wrong encoding; Persian texts without a known extension were often not
    recognised; texts over 32 MB were not shown at all; videos named .ts are no text;
  - Markdown: names_with_underscores lost their underscores, text between "<" and ">" and addresses in brackets vanished;
    a long file in one line took half a minute and more;
  - dates were those of London, not of this place; `.gz` files were listed with 0 bytes;
  - the tray menu came twice, and the icon was lost when Explorer restarted; `lbfglance <file>` with a relative path;
  - Persian: the parts beside the file name were mixed up; dark mode: light scroll bars.
- `--no-hook`: previews from the command line without watching the keyboard (tests).
- Not yet: common file dialogs, audio/video, fonts.
