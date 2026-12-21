mod capture;
mod layer;
mod markup;
mod overlay;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, GrayImage, ImageEncoder, RgbaImage};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "usage: loupe [region|annotate|ocr|full]";

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "region".into());
    if !matches!(mode.as_str(), "region" | "annotate" | "ocr" | "full") {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    if let Err(e) = run(&mode) {
        eprintln!("loupe: {e}");
        std::process::exit(1);
    }
}

fn run(mode: &str) -> Res<()> {
    let shot = capture::active_screen()?;
    let mut img = RgbaImage::from_raw(shot.width, shot.height, shot.rgba).ok_or("capture size mismatch")?;
    if mode != "full" {
        let Some(sel) = overlay::select(&img, mode == "annotate")? else {
            return Ok(()); // cancelled
        };
        for r in sel.pixelate {
            markup::pixelate(&mut img, r);
        }
        let (x, y, w, h) = sel.crop;
        img = image::imageops::crop_imm(&img, x, y, w, h).to_image();
        if let Some(layer) = sel.marks {
            markup::blend_premul(&mut img, &layer);
        }
    }
    if mode == "ocr" {
        let g = ocr_prep(&img);
        let png = encode_png(&g, g.width(), g.height(), ExtendedColorType::L8)?;
        let text = pipe_through("tesseract", &["stdin", "stdout", "--dpi", "300"], &png)?;
        let text = String::from_utf8_lossy(&text);
        let text = text.trim();
        if text.is_empty() {
            return Err("no text recognized".into());
        }
        println!("{text}");
        return copy("text/plain;charset=utf-8", text.as_bytes());
    }
    let png = encode_png(&img, img.width(), img.height(), ExtendedColorType::Rgba8)?;
    // shortcut: fixed dir, ignores XDG_PICTURES_DIR; read user-dirs.dirs if anyone relocates Pictures.
    let dir = std::path::Path::new(&std::env::var("HOME")?).join("Pictures/Screenshots");
    std::fs::create_dir_all(&dir)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    let path = dir.join(format!("loupe-{ts}.png"));
    std::fs::write(&path, &png)?;
    copy("image/png", &png)?;
    println!("{}", path.display());
    Ok(())
}

fn encode_png(raw: &[u8], w: u32, h: u32, color: ExtendedColorType) -> Res<Vec<u8>> {
    let mut out = Vec::new();
    // Fast compression: encode time is on the hotkey's critical path; disk is cheap.
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive).write_image(raw, w, h, color)?;
    Ok(out)
}

/// Tesseract is tuned for dark-on-light print at ~300 DPI; screen text is small and often light-on-dark.
fn ocr_prep(img: &RgbaImage) -> GrayImage {
    let mut g = image::imageops::grayscale(img);
    let mean = g.iter().map(|&v| v as u64).sum::<u64>() / (g.len() as u64).max(1);
    if mean < 128 {
        image::imageops::invert(&mut g);
    }
    image::imageops::resize(&g, g.width() * 2, g.height() * 2, image::imageops::FilterType::CatmullRom)
}

/// wl-copy forks to keep serving the clipboard after we exit, so its stdout must not be a pipe we wait on.
fn copy(mime: &str, data: &[u8]) -> Res<()> {
    run_with_stdin("wl-copy", &["--type", mime], data, Stdio::null()).map(drop)
}

fn pipe_through(cmd: &str, args: &[&str], input: &[u8]) -> Res<Vec<u8>> {
    run_with_stdin(cmd, args, input, Stdio::piped())
}

fn run_with_stdin(cmd: &str, args: &[&str], input: &[u8], stdout: Stdio) -> Res<Vec<u8>> {
    let mut child = Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(stdout)
        .spawn()
        .map_err(|e| format!("{cmd}: {e}"))?;
    child.stdin.take().unwrap().write_all(input)?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(format!("{cmd} exited with {}", out.status).into());
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ocr_prep_inverts_dark_backgrounds_and_upscales() {
        let dark = RgbaImage::from_pixel(3, 2, image::Rgba([10, 10, 10, 255]));
        let g = ocr_prep(&dark);
        assert_eq!(g.dimensions(), (6, 4));
        assert!(g.iter().all(|&v| v > 200));
        let light = RgbaImage::from_pixel(3, 2, image::Rgba([240, 240, 240, 255]));
        assert!(ocr_prep(&light).iter().all(|&v| v > 200));
    }
}
