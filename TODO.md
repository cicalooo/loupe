# loupe TODO

## Fix
- [x] Overlay played KWin's open/close window animation (scale/fade effects). Now a layer-shell
      surface scoped `utility`: the only type KWin 6.8 scale/fade/glide/fadingpopups/slidingpopups all skip (`notification` still slid in).
- [ ] Active screen only; no cross-monitor drag (CaptureWorkspace + one layer surface per output).
- [ ] OCR language fixed to `eng`.
- [ ] Overlay input: no scroll or key repeat mapped (`src/layer.rs`).

## Next
- [x] M2 `loupe annotate`: arrow, box, numbered steps, pixelate, undo (Ctrl+Z), Enter/Ctrl+C to finish.
- [x] Text tool (T): click, type, Enter or click elsewhere commits, Esc drops it.
- [x] Resize the selection by its edges/corners, Shift+drag to move; cursor shows the grip.
- [ ] Later: text formatting, colour/width picker.
- [x] M3 `loupe pin`: region floats above windows in place; drag, Ctrl+C, Esc/right-click.
- [x] M3 auto-redact (R in annotate): OCR word boxes, pixelate emails/IPs/keys/tokens/JWTs.
- M4 PipeWire clips.
