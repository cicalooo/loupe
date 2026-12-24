# loupe

A fast screenshot, OCR and screen-recording tool for **KDE Plasma 6 on Wayland**, written in Rust.

Press a hotkey and the screen freezes, so you can select, mark up, copy text from, pin or record a region.
loupe calls KWin's screenshot interface directly and keeps a small daemon running, so the overlay
is up about 55 ms after the hotkey. On the author's machine a full-screen capture to file and
clipboard takes about 60 ms, against about 580 ms for Spectacle. `make bench` measures it on yours.

<!-- Example image goes here. -->

## Features

- **Region capture.** The screen freezes and dims at once, with no compositor animation. Drag a region, then copy and save it with Enter or Ctrl+C.
- **Magnifier and colour picker.** Press M while selecting to toggle a zoomed pixel grid at the cursor, so edges land exactly (it starts on for `loupe color`). Press C to copy the colour under the cursor as `#rrggbb`.
- **Markup:** arrows, lines, boxes, ellipses, pen, highlighter, numbered steps, pixelate/blackout redaction and text. Hold Shift while drawing for 45° lines/arrows or 1:1 shapes. Marks can be moved, restyled and deleted, with full undo and redo. Each mark has its own colour, size, text and redaction style.
- **Auto-redact.** One click pixelates (or blacks out) email addresses, IP addresses, URL credentials, API keys and tokens that OCR finds in the selection.
- **Copy text (OCR).** Runs Tesseract on the region and puts the text on the clipboard. It handles light-on-dark terminal text.
- **QR codes and barcodes.** Decodes every code in the region and puts the text on the clipboard.
- **Pin.** Floats the region above your windows as a reference. Drag it to move, scroll to zoom, Ctrl+C copies it, S saves it, and Esc or right-click closes it.
- **Record.** Records the region to MP4 or GIF, using NVENC or VA-API when available, optionally with system or microphone audio. The rest of the screen stays dimmed and a small toolbar shows a clock with Pause, Stop, GIF and Cancel buttons. None of this appears in the video.
- **Clipboard.** Images, text and recordings land on the clipboard as soon as they're done. Files are saved under your XDG Pictures and Videos folders with readable local timestamps.

## Requirements

- KDE Plasma 6 on Wayland. loupe uses KWin's `ScreenShot2` and screencast interfaces.
- A Rust toolchain to build (`rustup` or `rust`).

Runtime tools on Arch Linux:

```sh
sudo pacman -S wl-clipboard tesseract tesseract-data-eng zbar libnotify \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugin-pipewire gst-plugin-va pipewire ffmpeg
```

| Package | Needed for |
|---|---|
| `wl-clipboard` | Clipboard (`wl-copy`, and `wl-paste` for pasting into the text tool) |
| `tesseract`, `tesseract-data-<lang>` | OCR and auto-redact |
| `zbar` | Reading QR codes and barcodes |
| GStreamer packages, `pipewire` | Recording. NVENC (NVIDIA) or VA-API (`gst-plugin-va`, AMD/Intel) is used when available; otherwise OpenH264. |
| `ffmpeg` | GIF export and joining paused recording segments |
| `libnotify` | Save and action notifications |

## Install

```sh
git clone https://github.com/cicalooo/loupe
cd loupe
make install
```

`make install` puts these files in place:

- the binary at `~/.local/bin/loupe`
- a desktop entry in `~/.local/share/applications`
- a systemd user service, `loupe.service`, which it enables and starts

KWin only lets a program take screenshots if a desktop entry grants it, matched by the program's
path. Always run the installed `~/.local/bin/loupe`, and run `make install` again after rebuilding;
it also restarts the daemon.

### As an Arch package

`dist/arch/PKGBUILD` builds `loupe-screenshot-git` from this repository. It installs to `/usr`, and
it conflicts with GNOME's image viewer, `extra/loupe`, which also installs `/usr/bin/loupe`.

```sh
cd dist/arch && makepkg -si
systemctl --user enable --now loupe.service
```

### Hotkeys

Go to **System Settings → Keyboard → Shortcuts → Add New → Application…** and pick **Loupe**.
Each of its actions can get its own key:

| Action | Command |
|---|---|
| Capture Region | `loupe region` |
| Region with Toolbar | `loupe annotate` |
| Copy Text from Region | `loupe ocr` |
| Read QR Code from Region | `loupe qr` |
| Pin Region | `loupe pin` |
| Record Region (again to stop) | `loupe record` |
| Pick Colour | `loupe color` |
| Capture a Window | `loupe window` |
| Capture Last Region | `loupe last` |
| Capture Active Screen | `loupe full` |

## Usage

```
loupe region         drag a region, then use the toolbar (default)
loupe annotate       same, but always shows the toolbar, even with capture_on_release on
loupe ocr [LANGS]    drag → text to clipboard, e.g. `loupe ocr eng+deu`
loupe qr             drag → QR code / barcode text to clipboard
loupe pin            drag → floating pinned image
loupe record         drag → record; run again (or press Stop) to finish
loupe color          click a pixel → its hex colour to clipboard (C does this in any mode)
loupe window         click a window (KWin's picker) → file + clipboard; Esc cancels
loupe last           the previous region again → file + clipboard, no UI (before/after shots)
loupe full           active screen → file + clipboard, no UI
```

Add `--delay SECONDS` (1–60) to any capture mode to wait before the screen freezes, so you can open a menu
or hover a tooltip first: `loupe region --delay 3`. Use `-o PATH` (or `-o -` for stdout on screenshot modes)
to write to a specific path, `-h`/`--help` for usage, and `-V`/`--version` for the version.

### The region toolbar

After you drag a selection, it stays on screen with a toolbar and a live `W × H` pixel badge. Drag its edges or corners to resize
it, and Shift+drag to move it. The arrow keys move it one pixel at a time, and Shift+arrows move its
right or bottom edge. Press M to toggle the magnifier while selecting or resizing. Hold Shift while drawing
arrows/lines for 45° angles or boxes/ellipses/redactions for 1:1 squares and circles. Hovering a button shows
its name and shortcut in a strip next to the toolbar.

| Icon | Action | Key |
|---|---|---|
| Arrow, line, box, ellipse, pen, highlighter, numbered step, redact/pixelate, text | Markup tools | A, L, B, E, D, H, N, P, T |
| Move | Pick a mark to drag it, restyle it from the style panel, or delete it | V, then Delete |
| Colour dot | Style panel: 8 colours, small/medium/large, text font (sans/mono), bold, italic, background (outline/filled label), and redaction mode (pixelate/solid blackout) | 1–8, `[` `]`, scroll wheel for size |
| Redact | Auto-redact sensitive text | R |
| Undo, redo | Step back or forward through every change | Ctrl+Z, Ctrl+Shift+Z or Ctrl+Y |
| OCR | Copy the selection's text | |
| QR | Copy the text of QR codes and barcodes in the selection | |
| Pin | Pin the selection | |
| Record | Record the selection | |
| ✓ | Copy and save the PNG | Enter, Ctrl+C |
| ✕ | Cancel | Esc |

With the text tool, click to place text and type. Shift+Enter inserts a newline, Ctrl+V pastes from the clipboard,
Enter or a click elsewhere commits it, and Esc discards it.

### Recording

While recording, everything outside the region stays dimmed behind a red frame. A toolbar outside
the region shows the recorded time and four buttons:

- **Pause** / **Resume**: the clip skips the paused stretch. Joining the parts needs `ffmpeg`.
- **Stop** saves an MP4.
- **GIF** saves a GIF instead.
- **Cancel** discards the clip.

The rest of the screen stays usable, since clicks pass through everywhere except the toolbar.
Running `loupe record` again also stops and saves. Recordings go to `~/Videos/Screencasts/`, and the
file is copied to the clipboard so you can paste it into a chat or file manager.

### Output

| What | Where |
|---|---|
| Screenshots | `$XDG_PICTURES_DIR/Screenshots/loupe-YYYY-MM-DD_HH-MM-SS.png`, plus the clipboard |
| Recordings | `$XDG_VIDEOS_DIR/Screencasts/loupe-YYYY-MM-DD_HH-MM-SS.mp4` (or `.gif`), plus the clipboard as a file |
| OCR text | Clipboard (and stdout) |

## Configuration

Optional file: `~/.config/loupe/loupe.conf`

```ini
# Confirm the region as soon as the mouse is released, instead of showing the toolbar.
capture_on_release = true

# Show a notification after each screenshot, OCR, QR, colour pick, or error.
# (Recordings always get one.)
notify = true

# Where screenshots go (default: your XDG Pictures folder/Screenshots). ~/ is expanded.
save_dir = ~/Shots

# File format: png (default), jpg (quality 92) or webp (lossless). The clipboard always gets PNG.
format = webp

# Only copy screenshots to the clipboard; don't save a file.
copy_only = true

# Default Tesseract language list for OCR and auto-redact (e.g. eng+deu).
ocr_langs = eng+deu

# Recording: constant frame rate (default: as the compositor delivers frames),
# hide the cursor, stop on its own after N seconds, and add audio
# (none, system = what you hear, mic, or both mixed; Opus in the MP4).
record_fps = 30
record_cursor = false
record_max_seconds = 300
record_audio = system
```

loupe reads it on every capture, so you don't need to restart anything after editing it.

The last colour, size, text and redaction style you picked are remembered in `~/.local/state/loupe/style`.

## The daemon

`loupe.service` keeps the graphics stack warm, which removes about 80 ms of GPU-driver start-up
from every hotkey press. Without it, loupe still works and just starts a little slower:

```sh
systemctl --user disable --now loupe.service   # run without the daemon
systemctl --user enable --now loupe.service    # bring it back
```

## Limitations

- Captures only the active screen; you can't drag a selection across monitors.

## Uninstall

```sh
systemctl --user disable --now loupe.service
rm ~/.local/bin/loupe ~/.local/share/applications/loupe.desktop ~/.config/systemd/user/loupe.service
systemctl --user daemon-reload
```

## License

[GPL-3.0](LICENSE)
