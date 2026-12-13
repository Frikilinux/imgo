#[derive(Debug, Clone)]
pub struct Detected {
    pub mime: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Detects the real content type from the first bytes of the upload. Only
/// raster image types reported by `infer` are accepted. SVG is optional
/// because serving it inline is an XSS risk.
pub fn detect(prefix: &[u8], allow_svg: bool) -> Result<Detected, String> {
    let mime = if allow_svg && looks_like_svg(prefix) {
        // Checked before `infer`, which would classify XML as text/xml.
        "image/svg+xml".to_string()
    } else if let Some(kind) = infer::get(prefix) {
        kind.mime_type().to_string()
    } else {
        return Err("could not determine the file type (only images are accepted)".to_string());
    };

    if !mime.starts_with("image/") {
        return Err(format!("unsupported content type: {mime}"));
    }

    let (width, height) = imagesize::blob_size(prefix)
        .map(|size| (Some(size.width as u32), Some(size.height as u32)))
        .unwrap_or((None, None));

    Ok(Detected {
        mime,
        width,
        height,
    })
}

/// Canonical file extension used in public URLs. Extensions are not used for
/// content detection (that comes from the stored MIME type), but they help
/// browsers, tools and Cloudflare's default cache rules.
pub fn extension_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        _ => "img",
    }
}

pub fn is_allowed(mime: &str, allowed: &[String]) -> bool {
    allowed
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(mime))
}

fn looks_like_svg(prefix: &[u8]) -> bool {
    let sample = &prefix[..prefix.len().min(4096)];
    let Ok(text) = std::str::from_utf8(sample) else {
        return false;
    };
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("<svg")
        || (trimmed.starts_with("<?xml") && trimmed.to_ascii_lowercase().contains("<svg"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 1x1 transparent PNG.
    const PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn detects_png() {
        let detected = detect(PNG, false).unwrap();
        assert_eq!(detected.mime, "image/png");
        assert_eq!(detected.width, Some(1));
        assert_eq!(detected.height, Some(1));
    }

    #[test]
    fn rejects_text() {
        assert!(detect(b"hello world", false).is_err());
    }

    #[test]
    fn svg_is_opt_in() {
        let svg = b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert!(detect(svg, false).is_err());
        assert_eq!(detect(svg, true).unwrap().mime, "image/svg+xml");
    }

    #[test]
    fn allowlist_is_case_insensitive() {
        assert!(is_allowed(
            "image/png",
            &["image/png".to_string(), "image/jpeg".to_string()]
        ));
        assert!(!is_allowed("image/gif", &["image/png".to_string()]));
    }
}
