# loupe TODO

## Fix
- [x] Overlay played KWin's open/close window animation (scale/fade effects). Now a layer-shell
      surface scoped `utility`: the only type KWin 6.8 scale/fade/glide/fadingpopups/slidingpopups all skip (`notification` still slid in).
- [ ] Active screen only; no cross-monitor drag (CaptureWorkspace + one layer surface per output).
- [x] OCR languages: `loupe ocr eng+deu` (default eng); install `tesseract-data-<lang>`.
- [x] Overlay input: scroll wheel changes mark size; held keys repeat at the compositor rate (text tool, Backspace, Ctrl+Z).

- [x] Overlay lag: `loupe daemon` (systemd user unit) keeps Wayland+EGL warm; hotkey to first frame ~55 ms (was 110-165 ms + launch).

## Next
- [x] M2 `loupe annotate`: arrow, box, numbered steps, pixelate, undo (Ctrl+Z), Enter/Ctrl+C to finish.
- [x] Text tool (T): click, type, Enter or click elsewhere commits, Esc drops it.
- [x] Resize the selection by its edges/corners, Shift+drag to move; cursor shows the grip.
- [x] Style panel (colour dot in the toolbar): 8 colours (1-8), S/M/L size ([ ]), text font sans/mono and outline/filled label; each mark keeps its style; the last style is remembered in `$XDG_STATE_HOME/loupe/style`.
- [x] M3 `loupe pin`: region floats above windows in place; drag, Ctrl+C, Esc/right-click.
- [x] M3 auto-redact (R in annotate): OCR word boxes, pixelate emails/IPs/keys/tokens/JWTs.
- [x] M4 `loupe record`: region → KWin zkde_screencast → GStreamer H.264 MP4 (NVENC or openh264); run again to stop; file URI to clipboard; notification with Open / Show in folder (screenshots too with `notify = true`).
- [x] Recording spotlight: outside of the region stays dimmed, red frame, toolbar with clock + Stop/Cancel (outside the region, click-through elsewhere).
- [x] GIF export: GIF button in the recording toolbar (ffmpeg palettegen/paletteuse, 15 fps).
- [x] Region mode merged: drag → icon toolbar (markup, redact, undo, OCR, pin, record, copy & save, cancel). Enter/Ctrl+C copy & save. `capture_on_release = true` in `~/.config/loupe/loupe.conf` restores instant capture; `annotate` = region that always shows the toolbar; `ocr`/`pin`/`record` stay instant shortcuts.
- [x] Magnifier (15×15 px zoom + hex/position) while selecting; C copies the colour under the cursor; `loupe color` picks on click.
- [x] QR / barcode reading: toolbar button and `loupe qr` (zbarimg), text to clipboard.
- [x] `loupe last`: re-capture the previous region (kept in `$XDG_RUNTIME_DIR/loupe-last`). Arrow keys nudge the selection.
- [x] `loupe window`: KWin's interactive picker (CaptureInteractive kind 0), with title bar, no shadow. `--delay N`.
- [x] loupe.conf output settings: `save_dir`, `format = png|jpg|webp`, `copy_only`.
- [x] Recording options in loupe.conf: `record_fps`, `record_cursor`, `record_max_seconds`, `record_audio = system|mic|both` (pulsesrc → Opus in the MP4).
- [x] Text bold (faux: drawn twice, the bundled fonts have no bold face) and italic (egui skew).
- [x] Tools: line, ellipse, pen, highlighter; Move tool (drag, restyle via panel, Delete); undo/redo over every change (snapshots).
- [x] Recording pause/resume: each pause ends an MP4 segment on the same KWin stream; Stop joins them (ffmpeg concat, lossless). `loupe record` again now signals the recording loupe (SIGINT handler), not gst-launch.
- [x] Magnifier off by default, M toggles it.
- [x] Toolbar label dock: the hovered button's name shows in a strip next to the bar, instantly.
