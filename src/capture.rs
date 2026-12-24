//! Frozen-frame capture through KWin's restricted ScreenShot2 D-Bus interface (what Spectacle uses).
use std::collections::HashMap;
use std::io::{pipe, Read};
use std::os::fd::AsFd;
use zbus::zvariant::{Fd, OwnedValue, Value};

pub struct Shot {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

// QImage::Format values KWin may hand back.
const RGB32: u32 = 4;
const ARGB32: u32 = 5;
const ARGB32_PREMUL: u32 = 6;
const RGBX8888: u32 = 16;
const RGBA8888: u32 = 17;
const RGBA8888_PREMUL: u32 = 18;

// shortcut: active screen only (no cross-monitor drag); upgrade to CaptureWorkspace + one viewport per output.
pub fn active_screen() -> Result<Shot, Box<dyn std::error::Error>> {
    capture(None)
}

/// KWin's own picker: click a window to capture it (with its title bar), Esc to cancel. None if cancelled.
pub fn pick_window() -> Result<Option<Shot>, Box<dyn std::error::Error>> {
    match capture(Some(0)) {
        Err(e) if e.to_string().contains("Cancelled") => Ok(None),
        r => r.map(Some),
    }
}

use std::sync::Mutex;

static SESSION: Mutex<Option<zbus::blocking::Connection>> = Mutex::new(None);

fn session_conn() -> Result<zbus::blocking::Connection, zbus::Error> {
    let mut guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = guard.as_ref() {
        return Ok(c.clone());
    }
    let c = zbus::blocking::Connection::session()?;
    *guard = Some(c.clone());
    Ok(c)
}

/// `CaptureActiveScreen`, or `CaptureInteractive` of `kind` (0 = window).
fn capture(interactive: Option<u32>) -> Result<Shot, Box<dyn std::error::Error>> {
    let (mut rx, tx) = pipe()?;
    // KWin writes after replying, and a 4K frame overflows the pipe buffer: drain concurrently.
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        rx.read_to_end(&mut buf).map(|_| buf)
    });

    let conn = session_conn()?;
    let opts: HashMap<&str, Value> = HashMap::from([
        ("native-resolution", Value::from(true)),
        ("include-cursor", Value::from(false)),
        ("include-decoration", Value::from(true)),
        ("include-shadow", Value::from(false)),
    ]);
    let fd = Fd::from(tx.as_fd());
    let (dest, path, iface) = (Some("org.kde.KWin"), "/org/kde/KWin/ScreenShot2", Some("org.kde.KWin.ScreenShot2"));
    let reply = match interactive {
        None => conn.call_method(dest, path, iface, "CaptureActiveScreen", &(opts, fd)),
        Some(kind) => conn.call_method(dest, path, iface, "CaptureInteractive", &(kind, opts, fd)),
    };
    drop(tx); // our write end must close or read_to_end never sees EOF
    let meta: HashMap<String, OwnedValue> = reply
        .map_err(|e| {
            if !matches!(e, zbus::Error::MethodError(..)) {
                *SESSION.lock().unwrap_or_else(|g| g.into_inner()) = None; // drop stale bus connection
            }
            match e {
                zbus::Error::MethodError(name, ..) if name.as_str().ends_with("Cancelled") => "Cancelled".to_string(),
                e => format!("{e}\n(KWin only allows the exe named in loupe.desktop's Exec: run `make install` and use the installed loupe)"),
            }
        })?
        .body()
        .deserialize()?;
    let data = reader.join().expect("reader thread panicked")?;

    let get = |k: &str| -> Result<u32, Box<dyn std::error::Error>> {
        Ok(u32::try_from(meta.get(k).ok_or(format!("reply lacks {k}"))?)?)
    };
    let (w, h, stride, format) = (get("width")?, get("height")?, get("stride")?, get("format")?);
    Ok(Shot { width: w, height: h, rgba: to_rgba(&data, w, h, stride, format)? })
}

/// Converts a KWin raw buffer to tightly packed, straight-alpha RGBA.
pub fn to_rgba(data: &[u8], w: u32, h: u32, stride: u32, format: u32) -> Result<Vec<u8>, String> {
    let (bgra, premul) = match format {
        RGB32 | ARGB32 => (true, false), // 0xAARRGGBB words = BGRA bytes on little-endian
        ARGB32_PREMUL => (true, true),
        RGBX8888 | RGBA8888 => (false, false),
        RGBA8888_PREMUL => (false, true),
        f => return Err(format!("unsupported QImage format {f}")),
    };
    let (w, h, stride) = (w as usize, h as usize, stride as usize);
    if w == 0 || h == 0 {
        return Err(format!("empty capture: {w}x{h}"));
    }
    let row_bytes = w.checked_mul(4).ok_or_else(|| format!("capture too large: {w}x{h}"))?;
    let min_len = stride
        .checked_mul(h - 1)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or_else(|| format!("capture too large: {w}x{h} stride {stride}"))?;
    if stride < row_bytes || data.len() < min_len {
        return Err(format!("short buffer: {} bytes for {w}x{h} stride {stride}", data.len()));
    }
    let out_len = row_bytes.checked_mul(h).ok_or_else(|| format!("capture too large: {w}x{h}"))?;
    let mut out = Vec::with_capacity(out_len);
    for row in data.chunks(stride).take(h) {
        for p in row[..row_bytes].as_chunks::<4>().0 {
            let (mut r, mut g, mut b) = if bgra { (p[2], p[1], p[0]) } else { (p[0], p[1], p[2]) };
            let a = if format == RGB32 || format == RGBX8888 { 255 } else { p[3] };
            if premul && a != 0 && a != 255 {
                let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                (r, g, b) = (un(r), un(g), un(b));
            }
            out.extend_from_slice(&[r, g, b, a]);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_premul_with_row_padding() {
        // 2x2, stride 12 (4 bytes padding per row)
        let data = [
            0, 0, 255, 255, /*red*/ 255, 0, 0, 255, /*blue*/ 9, 9, 9, 9,
            0, 64, 0, 128, /*half-alpha green, premul*/ 1, 2, 3, 0, /*transparent*/ 9, 9, 9, 9,
        ];
        let out = to_rgba(&data, 2, 2, 12, ARGB32_PREMUL).unwrap();
        assert_eq!(out, [255, 0, 0, 255, 0, 0, 255, 255, 0, 128, 0, 128, 3, 2, 1, 0]);
    }

    #[test]
    fn rgbx_forces_opaque_and_rejects_short_or_unknown() {
        assert_eq!(to_rgba(&[1, 2, 3, 0], 1, 1, 4, RGBX8888).unwrap(), [1, 2, 3, 255]);
        assert!(to_rgba(&[0; 7], 2, 1, 8, RGBA8888).is_err());
        assert!(to_rgba(&[0; 4], 1, 1, 4, 99).is_err());
        assert!(to_rgba(&[], 0, 1, 0, RGBA8888).is_err()); // stride 0 must not panic in chunks(0)
        assert!(to_rgba(&[0; 4], 1, 0, 4, RGBA8888).is_err());
        assert!(to_rgba(&[0; 4], u32::MAX, 2, u32::MAX, RGBA8888).is_err());
    }
}
