# loupe TODO

## Fix
- [x] Overlay played KWin's open/close window animation (scale/fade effects). Now a layer-shell
      surface scoped `utility`: the only type KWin 6.8 scale/fade/glide/fadingpopups/slidingpopups all skip (`notification` still slid in).
- [ ] Active screen only; no cross-monitor drag (CaptureWorkspace + one layer surface per output).
- [ ] Save dir ignores `XDG_PICTURES_DIR`.
- [ ] OCR language fixed to `eng`.
- [ ] Overlay input: only Esc/Enter keys and no scroll mapped (`src/layer.rs`).

## Next
- M2 markup on the overlay: arrows, rect, numbered steps, blur/pixelate, undo.
- M3 pin window, redaction presets.
- M4 PipeWire clips.
