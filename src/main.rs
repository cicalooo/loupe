mod capture;
mod daemon;
mod layer;
mod markup;
mod overlay;
mod pin;
mod record;
mod redact;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, GrayImage, ImageEncoder, RgbaImage};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const USAGE: &str = "usage: loupe [region|annotate|ocr [LANGS]|pin|record|full|daemon]\n  LANGS: tesseract languages, e.g. eng+deu (default: tesseract's, eng)";

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "region".into());
    let langs = std::env::args().nth(2);
    let valid_mode = matches!(mode.as_str(), "region" | "annotate" | "ocr" | "pin" | "record" | "full" | "daemon");
    if !valid_mode || langs.as_deref().is_some_and(|l| mode != "ocr" || !valid_langs(l)) || std::env::args().nth(3).is_some() {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    if let Err(e) = run(&mode, langs.as_deref()) {
        eprintln!("loupe: {e}");
        std::process::exit(1);
    }
}

/// Tesseract language list like `eng` or `eng+deu+chi_sim`.
fn valid_langs(l: &str) -> bool {
    l.split('+').all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

fn run(mode: &str, langs: Option<&str>) -> Res<()> {
    if mode == "daemon" {
        return daemon::serve();
    }
    if mode == "record" && record::stop_running() {
        return Ok(()); // this invocation was the "stop" press
    }
    let spotlight = (mode == "record").then(record::prepare); // warm its graphics during selection
    let (img, at) = if mode == "full" {
        (capture_rgba()?, None)
    } else {
        // The daemon (if running) has graphics warm; otherwise pay the startup here.
        let picked = match daemon::request(mode)? {
            Some(reply) => reply,
            None => select(&mut layer::Gfx::new()?, mode)?,
        };
        let Some((img, at)) = picked else {
            return Ok(()); // cancelled
        };
        (img, Some(at))
    };
    if let (Some(at), "record") = (at, mode) {
        let path = out_path("VIDEOS", "Videos", "Screencasts", "mp4")?;
        return record::start(spotlight.unwrap(), at, img.width() as f32 / at.width(), &path);
    }
    if mode == "ocr" {
        let g = ocr_prep(&img);
        let png = encode_png(&g, g.width(), g.height(), ExtendedColorType::L8)?;
        let mut args = vec!["stdin", "stdout", "--dpi", "300"];
        if let Some(l) = langs {
            args.extend(["-l", l]);
        }
        let text = pipe_through("tesseract", &args, &png)?;
        let text = String::from_utf8_lossy(&text);
        let text = text.trim();
        if text.is_empty() {
            return Err("no text recognized".into());
        }
        println!("{text}");
        return copy("text/plain;charset=utf-8", text.as_bytes());
    }
    let png = encode_png(&img, img.width(), img.height(), ExtendedColorType::Rgba8)?;
    if let (Some(at), "pin") = (at, mode) {
        return pin::show(&img, at, &png);
    }
    let path = out_path("PICTURES", "Pictures", "Screenshots", "png")?;
    std::fs::write(&path, &png)?;
    copy("image/png", &png)?;
    println!("{}", path.display());
    Ok(())
}

/// A new timestamped file path in `<XDG_<kind>_DIR>/<sub>/`, creating the folder.
fn out_path(kind: &str, fallback: &str, sub: &str, ext: &str) -> Res<std::path::PathBuf> {
    let home = std::env::var("HOME")?;
    let config = std::env::var("XDG_CONFIG_HOME").unwrap_or_else(|_| format!("{home}/.config"));
    let user_dirs = std::fs::read_to_string(format!("{config}/user-dirs.dirs")).ok();
    let dir = user_dir(&home, user_dirs.as_deref(), kind, fallback).join(sub);
    std::fs::create_dir_all(&dir)?;
    let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    Ok(dir.join(format!("loupe-{ts}.{ext}")))
}

/// `XDG_<kind>_DIR` from user-dirs.dirs (`"$HOME/..."` or absolute), else `~/<fallback>`.
fn user_dir(home: &str, user_dirs: Option<&str>, kind: &str, fallback: &str) -> std::path::PathBuf {
    let key = format!("XDG_{kind}_DIR=");
    user_dirs
        .into_iter()
        .flat_map(str::lines)
        .find_map(|l| l.trim().strip_prefix(key.as_str()))
        .map(|v| v.trim_matches('"').replace("$HOME", home))
        .filter(|v| v.starts_with('/'))
        .map_or_else(|| std::path::Path::new(home).join(fallback), Into::into)
}

fn capture_rgba() -> Res<RgbaImage> {
    let shot = capture::active_screen()?;
    Ok(RgbaImage::from_raw(shot.width, shot.height, shot.rgba).ok_or("capture size mismatch")?)
}

/// Capture, let the user select (and annotate), and return the finished crop with its logical
/// on-screen rect. None if cancelled.
pub fn select(gfx: &mut layer::Gfx, mode: &str) -> Res<Option<(RgbaImage, egui::Rect)>> {
    let mut img = capture_rgba()?;
    let Some(sel) = overlay::select(gfx, &img, mode == "annotate")? else {
        return Ok(None);
    };
    for r in sel.pixelate {
        markup::pixelate(&mut img, r);
    }
    let (x, y, w, h) = sel.crop;
    let mut img = image::imageops::crop_imm(&img, x, y, w, h).to_image();
    if let Some(layer) = sel.marks {
        markup::blend_premul(&mut img, &layer);
    }
    Ok(Some((img, sel.at)))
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
pub fn copy(mime: &str, data: &[u8]) -> Res<()> {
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
    fn user_dir_follows_user_dirs() {
        let f = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_PICTURES_DIR=\"$HOME/Bilder\"\n";
        let pics = |f| user_dir("/h", f, "PICTURES", "Pictures");
        assert_eq!(pics(Some(f)), std::path::Path::new("/h/Bilder"));
        assert_eq!(pics(Some("XDG_PICTURES_DIR=\"/mnt/pics\"")), std::path::Path::new("/mnt/pics"));
        assert_eq!(pics(None), std::path::Path::new("/h/Pictures"));
        assert_eq!(pics(Some("XDG_PICTURES_DIR=\"rel\"")), std::path::Path::new("/h/Pictures"));
        assert_eq!(user_dir("/h", Some(f), "VIDEOS", "Videos"), std::path::Path::new("/h/Videos"));
    }

    #[test]
    fn validates_tesseract_language_lists() {
        assert!(["eng", "eng+deu", "chi_sim+eng"].iter().all(|l| valid_langs(l)));
        assert!(!["", "eng+", "+eng", "eng deu", "../x", "eng;rm"].iter().any(|l| valid_langs(l)));
    }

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
