//! Auto-redaction: OCR the selection for word boxes and pixelate words that look sensitive.
//! Over-matching is the safe failure, so the patterns are deliberately loose.
use crate::markup::Crop;
use image::RgbaImage;

/// Word boxes (absolute image pixels, padded) in `crop` that look like secrets or identifiers.
pub fn find(img: &RgbaImage, crop: Crop, langs: Option<&str>) -> Result<Vec<Crop>, Box<dyn std::error::Error>> {
    let (x, y, w, h) = crop;
    let region = image::imageops::crop_imm(img, x, y, w, h).to_image();
    let g = crate::ocr_prep(&region); // 2x upscale: boxes come back in doubled pixels
    let png = crate::encode_png(&g, g.width(), g.height(), image::ExtendedColorType::L8)?;
    let mut args = vec!["stdin", "stdout", "--dpi", "300"];
    if let Some(l) = langs {
        args.extend(["-l", l]);
    }
    args.push("tsv");
    let tsv = crate::pipe_through("tesseract", &args, &png)?;
    Ok(words(&String::from_utf8_lossy(&tsv))
        .filter(|(_, word)| sensitive(word))
        .filter_map(|(b, _)| word_box(crop, b))
        .collect())
}

/// Maps a 2x-upscaled OCR word box into padded absolute image pixels clamped to `crop`.
fn word_box((x, y, w, h): Crop, (l, t, bw, bh): (u32, u32, u32, u32)) -> Option<Crop> {
    const PAD: u32 = 3;
    let (x0, y0) = ((l / 2).saturating_sub(PAD), (t / 2).saturating_sub(PAD));
    let (x1, y1) = (l.saturating_add(bw).div_ceil(2).saturating_add(PAD).min(w), t.saturating_add(bh).div_ceil(2).saturating_add(PAD).min(h));
    let (rw, rh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    (rw > 0 && rh > 0).then_some((x + x0, y + y0, rw, rh))
}

/// Word-level rows of tesseract TSV: (left, top, width, height) and text.
fn words(tsv: &str) -> impl Iterator<Item = ((u32, u32, u32, u32), &str)> {
    tsv.lines().skip(1).filter_map(|line| {
        let f: Vec<&str> = line.split('\t').collect();
        let n = |i: usize| f.get(i)?.parse::<u32>().ok();
        (f.len() == 12 && f[0] == "5" && !f[11].trim().is_empty()).then_some(((n(6)?, n(7)?, n(8)?, n(9)?), f[11]))
    })
}

fn trim_word(word: &str) -> &str {
    let w = word.trim_matches(|c: char| "()[]{}<>\"'`,;!?".contains(c));
    w.strip_suffix('.').unwrap_or(w)
}

pub fn sensitive(word: &str) -> bool {
    let w = trim_word(word);
    if sensitive_atom(w) || url_creds(w) {
        return true;
    }
    if let Some((k, v)) = w.split_once('=') && !k.is_empty() && !v.is_empty() && sensitive_atom(trim_word(v)) {
        return true;
    }
    if let Some((k, v)) = w.split_once(':')
        && !k.is_empty()
        && !v.is_empty()
        && k.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
        && sensitive_atom(trim_word(v))
    {
        return true;
    }
    false
}

fn sensitive_atom(w: &str) -> bool {
    email(w) || ipv4(w) || ipv6(w) || token(w)
}

fn url_creds(w: &str) -> bool {
    let Some((_, rest)) = w.split_once("://") else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.split_once('@').is_some_and(|(user, host)| !user.is_empty() && !host.is_empty())
}

fn email(w: &str) -> bool {
    w.split_once('@').is_some_and(|(user, host)| !user.is_empty() && host.contains('.') && !host.starts_with('.'))
}

fn ipv4(w: &str) -> bool {
    let addr = w.split(['/', ':']).next().unwrap_or(""); // drop CIDR suffix or port
    let parts: Vec<&str> = addr.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
}

fn ipv6(w: &str) -> bool {
    let colons = w.matches(':').count();
    (colons >= 3 || (colons >= 2 && w.contains("::")))
        && w.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '/' || c == '.')
}

/// API keys, hashes, base64 secrets, JWTs: long runs mixing letters and digits.
fn token(w: &str) -> bool {
    let jwt = w.starts_with("eyJ") && w.matches('.').count() == 2;
    let dotted = {
        let parts: Vec<&str> = w.split('.').collect();
        (2..=3).contains(&parts.len())
            && parts.iter().all(|p| !p.is_empty())
            && w.chars().all(|c| c.is_ascii_alphanumeric() || "_-+.=".contains(c))
            && w.chars().filter(|c| c.is_ascii_digit()).count() >= 3
    };
    w.len() >= 20
        && (jwt || dotted || w.chars().all(|c| c.is_ascii_alphanumeric() || "_-+=/".contains(c)))
        && w.chars().any(|c| c.is_ascii_digit())
        && w.chars().any(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_secrets_and_identifiers() {
        for w in [
            "alice@example.com",
            "<bob.smith@corp.co.uk>,",
            "192.168.1.20",
            "10.0.0.1:8080",
            "172.16.1.2/24",
            "fe80::1ff:fe23:4567:890a",
            "2001:db8::1",
            "ghp_1a2B3c4D5e6F7g8H9i0JkLmNoPqRsT",
            "sk-proj-AbC123dEf456GhI789",
            "AKIAIOSFODNN7EXAMPLE",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.dozjgNryP4J3jVmNHl0w5N",
            "d41d8cd98f00b204e9800998ecf8427e",
            "token=ghp_1a2B3c4D5e6F7g8H9i0JkLmNoPqRsT",
            "Authorization:eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0.dozjgNryP4J3jVmNHl0w5N",
            "SG.ab12CD34ef56.gh78IJ90kl12",
            "https://admin:s3cr3t@internal/db",
            "mail:alice@example.com",
        ] {
            assert!(sensitive(w), "{w}");
        }
    }

    #[test]
    fn leaves_ordinary_words() {
        for w in [
            "hello",
            "12:30:45",
            "v1.2.3",
            "1.2.3.4.5",
            "999.1.1.1",
            "@",
            "user@",
            "internationalization",
            "2026-12-21",
            "/usr/share/applications",
            "org.freedesktop.FileManager1",
            "foo=bar",
            "https://example.com/a/b",
            "key:normalword",
        ] {
            assert!(!sensitive(w), "{w}");
        }
    }

    #[test]
    fn parses_word_rows_from_tsv() {
        let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
                   4\t1\t1\t1\t1\t0\t10\t10\t300\t30\t-1\t\n\
                   5\t1\t1\t1\t1\t1\t20\t12\t100\t28\t96.5\tkey:\n\
                   5\t1\t1\t1\t1\t2\t130\t12\t90\t28\t91.0\ta@b.io\n";
        let w: Vec<_> = words(tsv).collect();
        assert_eq!(w, [((20, 12, 100, 28), "key:"), ((130, 12, 90, 28), "a@b.io")]);
    }

    #[test]
    fn word_box_clamps_and_never_underflows() {
        assert_eq!(word_box((10, 20, 100, 50), (20, 10, 40, 20)), Some((17, 22, 26, 16)));
        // Past the right/bottom edge of crop: must return None instead of panicking on underflow.
        assert_eq!(word_box((10, 20, 100, 50), (300, 10, 20, 20)), None);
        assert_eq!(word_box((10, 20, 100, 50), (10, 200, 20, 20)), None);
    }
}
