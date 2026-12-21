# loupe TODO

## Fix
- [x] Overlay played KWin's open/close window animation (scale/fade effects). Now a layer-shell
      surface scoped `utility`: the only type KWin 6.8 scale/fade/glide/fadingpopups/slidingpopups all skip (`notification` still slid in).
- [ ] Active screen only; no cross-monitor drag (CaptureWorkspace + one layer surface per output).
- [ ] Save dir ignores `XDG_PICTURES_DIR`.
- [ ] OCR language fixed to `eng`.
- [ ] Overlay input: no scroll or key repeat mapped (`src/layer.rs`).

## Next
- [x] M2 `loupe annotate`: arrow, box, numbered steps, pixelate, undo (Ctrl+Z), Enter/Ctrl+C to finish.
- [x] Text tool (T): click, type, Enter or click elsewhere commits, Esc drops it.
- [ ] M2 follow-ups: colour/width picker, move/resize the selection after release.
- M3 pin window, redaction presets.
- M4 PipeWire clips.
