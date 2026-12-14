//! Lossless metadata stripping for raster images.
//!
//! Privacy mode removes EXIF, XMP, IPTC, comments, ICC profiles and other
//! ancillary metadata without re-encoding the pixels. PNG, JPEG, WebP and GIF
//! are supported; AVIF and SVG are returned unchanged.
//!
//! JPEG and WebP keep only a minimal EXIF Orientation tag when the original
//! image relied on it (values 2-8), so photos from phones still display
//! upright after the rest of the metadata is discarded.

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Removes metadata from `data` for the given MIME type. Unsupported formats
/// and malformed inputs are returned unchanged so that privacy mode never
/// blocks an upload; callers can compare the result to detect a rewrite.
pub fn strip(mime: &str, data: &[u8]) -> Vec<u8> {
    let stripped = match mime {
        "image/png" => strip_png(data),
        "image/jpeg" => strip_jpeg(data),
        "image/webp" => strip_webp(data),
        "image/gif" => strip_gif(data),
        _ => return data.to_vec(),
    };
    stripped.unwrap_or_else(|_| data.to_vec())
}

fn strip_png(data: &[u8]) -> Result<Vec<u8>, String> {
    if !data.starts_with(PNG_SIGNATURE) {
        return Err("missing PNG signature".into());
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(PNG_SIGNATURE);

    let mut pos = PNG_SIGNATURE.len();
    let mut saw_ihdr = false;
    let mut saw_iend = false;
    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
        let end = pos
            .checked_add(12)
            .and_then(|value| value.checked_add(len))
            .ok_or("PNG chunk overflow")?;
        if end > data.len() {
            return Err("truncated PNG chunk".into());
        }
        let chunk_type = &data[pos + 4..pos + 8];
        // Keep critical chunks and rendering/transparency metadata; drop text,
        // EXIF, timestamps, ICC profiles and unknown ancillary chunks.
        let keep = matches!(
            chunk_type,
            b"IHDR"
                | b"PLTE"
                | b"IDAT"
                | b"IEND"
                | b"tRNS"
                | b"gAMA"
                | b"cHRM"
                | b"sRGB"
                | b"bKGD"
                | b"pHYs"
        );
        if chunk_type == b"IHDR" {
            saw_ihdr = true;
        }
        if chunk_type == b"IEND" {
            saw_iend = true;
            if keep {
                out.extend_from_slice(&data[pos..end]);
            }
            break;
        }
        if keep {
            out.extend_from_slice(&data[pos..end]);
        }
        pos = end;
    }
    if !saw_ihdr || !saw_iend {
        return Err("incomplete PNG".into());
    }
    Ok(out)
}

fn strip_jpeg(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 2 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err("missing JPEG start marker".into());
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..2]);
    let mut pos = 2usize;
    let mut orientation: Option<u8> = None;
    let mut saw_sos = false;

    loop {
        if pos >= data.len() || data[pos] != 0xFF {
            return Err("invalid JPEG marker".into());
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            return Err("truncated JPEG marker".into());
        }
        let marker = data[pos];
        pos += 1;
        match marker {
            0xD9 => {
                out.extend_from_slice(&[0xFF, 0xD9]);
                break;
            }
            0x01 => {
                out.extend_from_slice(&[0xFF, marker]);
                continue;
            }
            0xD0..=0xD7 => {
                out.extend_from_slice(&[0xFF, marker]);
                continue;
            }
            _ => {}
        }
        if pos + 2 > data.len() {
            return Err("truncated JPEG segment".into());
        }
        let len = usize::from(u16::from_be_bytes([data[pos], data[pos + 1]]));
        if len < 2 || pos + len > data.len() {
            return Err("invalid JPEG segment length".into());
        }
        let segment = &data[pos..pos + len];
        let payload = &data[pos + 2..pos + len];
        match marker {
            0xDA => {
                // Start of scan: keep the header, then copy entropy-coded data
                // up to the next non-stuffed, non-restart marker.
                saw_sos = true;
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(segment);
                pos += len;
                let start = pos;
                loop {
                    if pos >= data.len() {
                        return Err("truncated JPEG scan".into());
                    }
                    if data[pos] != 0xFF {
                        pos += 1;
                        continue;
                    }
                    if pos + 1 >= data.len() {
                        return Err("truncated JPEG scan".into());
                    }
                    let next = data[pos + 1];
                    if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                        pos += 2;
                        continue;
                    }
                    out.extend_from_slice(&data[start..pos]);
                    break;
                }
                continue;
            }
            // APP0 (JFIF) and APP14 (Adobe color transform) are needed to
            // decode the image; keep them.
            0xE0 | 0xEE => {
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(segment);
            }
            // APP1: EXIF and/or XMP. Drop it and remember Orientation.
            0xE1 => {
                if let Some(value) = exif_orientation(payload) {
                    if value != 1 {
                        orientation = Some(value);
                    }
                }
            }
            // APP2 (ICC) .. APP13 (IPTC/Photoshop), APP15, COM.
            0xE2..=0xED | 0xEF | 0xFE => {}
            _ => {
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(segment);
            }
        }
        pos += len;
    }

    if !saw_sos {
        return Err("JPEG has no image data".into());
    }
    if let Some(value) = orientation {
        let payload = minimal_orientation_payload(true, value);
        let len = u16::try_from(payload.len() + 2).map_err(|_| "EXIF segment too large")?;
        let mut segment = Vec::with_capacity(payload.len() + 4);
        segment.extend_from_slice(&[0xFF, 0xE1]);
        segment.extend_from_slice(&len.to_be_bytes());
        segment.extend_from_slice(&payload);
        out.splice(2..2, segment);
    }
    Ok(out)
}

fn strip_webp(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("invalid WebP header".into());
    }
    let mut kept: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    let mut has_vp8x = false;
    let mut orientation: Option<u8> = None;
    let mut exif_had_prefix = false;

    let mut pos = 12usize;
    while pos < data.len() {
        if pos + 8 > data.len() {
            return Err("truncated WebP chunk".into());
        }
        let fourcc: [u8; 4] = data[pos..pos + 4].try_into().unwrap();
        let size = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let data_start = pos + 8;
        let data_end = data_start.checked_add(size).ok_or("WebP chunk overflow")?;
        if data_end > data.len() {
            return Err("truncated WebP chunk data".into());
        }
        let payload = &data[data_start..data_end];
        let padded = data_end + (size & 1);
        if padded > data.len() {
            return Err("truncated WebP padding".into());
        }
        match &fourcc {
            b"EXIF" => {
                exif_had_prefix = payload.starts_with(b"Exif\0\0");
                if let Some(value) = exif_orientation(payload) {
                    if value != 1 {
                        orientation = Some(value);
                    }
                }
            }
            b"XMP " | b"ICCP" => {}
            b"VP8X" => {
                has_vp8x = true;
                if payload.len() < 4 {
                    return Err("invalid VP8X chunk".into());
                }
                let mut vp8x = payload.to_vec();
                // Clear ICC (0x20), EXIF (0x08) and XMP (0x04) flags.
                vp8x[0] &= !(0x20 | 0x08 | 0x04);
                kept.push((fourcc, vp8x));
            }
            _ => kept.push((fourcc, payload.to_vec())),
        }
        pos = padded;
    }

    if let Some(value) = orientation {
        if has_vp8x {
            if let Some((_, vp8x)) = kept.iter_mut().find(|(fourcc, _)| fourcc == b"VP8X") {
                vp8x[0] |= 0x08;
            }
            kept.push((
                *b"EXIF",
                minimal_orientation_payload(exif_had_prefix, value),
            ));
        }
    }

    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    for (fourcc, payload) in &kept {
        out.extend_from_slice(fourcc);
        let size = u32::try_from(payload.len()).map_err(|_| "WebP chunk too large")?;
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
    }
    let riff_size = u32::try_from(out.len() - 8).map_err(|_| "WebP too large")?;
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());
    Ok(out)
}

fn strip_gif(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 13 || (&data[..6] != b"GIF87a" && &data[..6] != b"GIF89a") {
        return Err("invalid GIF header".into());
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..13]);
    let packed = data[10];
    let mut pos = 13usize;
    if packed & 0x80 != 0 {
        let table_len = 3 * (1usize << ((packed & 0x07) + 1));
        if pos + table_len > data.len() {
            return Err("truncated GIF color table".into());
        }
        out.extend_from_slice(&data[pos..pos + table_len]);
        pos += table_len;
    }

    let mut saw_trailer = false;
    while pos < data.len() {
        match data[pos] {
            0x3B => {
                out.push(0x3B);
                saw_trailer = true;
                break;
            }
            0x21 => {
                let start = pos;
                if pos + 2 > data.len() {
                    return Err("truncated GIF extension".into());
                }
                let label = data[pos + 1];
                pos += 2;
                let keep = if label == 0xFF {
                    // Keep looping extensions (NETSCAPE2.0 / ANIMEXTS1.0);
                    // drop XMP and other application metadata.
                    let end = (start + 14).min(data.len());
                    let identifier = &data[(start + 3).min(end)..end];
                    identifier.starts_with(b"NETSCAPE2.0") || identifier.starts_with(b"ANIMEXTS1.0")
                } else {
                    !matches!(label, 0xFE | 0x01)
                };
                loop {
                    if pos >= data.len() {
                        return Err("truncated GIF sub-block".into());
                    }
                    let block_len = usize::from(data[pos]);
                    pos += 1;
                    if block_len == 0 {
                        break;
                    }
                    if pos + block_len > data.len() {
                        return Err("truncated GIF sub-block".into());
                    }
                    pos += block_len;
                }
                if keep {
                    out.extend_from_slice(&data[start..pos]);
                }
            }
            0x2C => {
                let start = pos;
                if pos + 10 > data.len() {
                    return Err("truncated GIF image descriptor".into());
                }
                let packed = data[pos + 9];
                pos += 10;
                if packed & 0x80 != 0 {
                    let table_len = 3 * (1usize << ((packed & 0x07) + 1));
                    if pos + table_len > data.len() {
                        return Err("truncated GIF local color table".into());
                    }
                    pos += table_len;
                }
                if pos >= data.len() {
                    return Err("truncated GIF image data".into());
                }
                pos += 1; // LZW minimum code size
                loop {
                    if pos >= data.len() {
                        return Err("truncated GIF image data".into());
                    }
                    let block_len = usize::from(data[pos]);
                    pos += 1;
                    if block_len == 0 {
                        break;
                    }
                    if pos + block_len > data.len() {
                        return Err("truncated GIF image data".into());
                    }
                    pos += block_len;
                }
                out.extend_from_slice(&data[start..pos]);
            }
            _ => return Err("unexpected GIF block".into()),
        }
    }
    if !saw_trailer {
        return Err("GIF is missing its trailer".into());
    }
    Ok(out)
}

/// Reads the EXIF Orientation tag (0x0112) from an APP1/EXIF payload.
fn exif_orientation(payload: &[u8]) -> Option<u8> {
    let tiff = payload.strip_prefix(b"Exif\0\0").unwrap_or(payload);
    if tiff.len() < 8 {
        return None;
    }
    let little = match &tiff[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read16 = |bytes: &[u8]| -> Option<u16> {
        let pair: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    };
    let read32 = |bytes: &[u8]| -> Option<u32> {
        let quad: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(quad)
        } else {
            u32::from_be_bytes(quad)
        })
    };
    if read16(&tiff[2..4])? != 42 {
        return None;
    }
    let ifd = read32(&tiff[4..8])? as usize;
    let count = usize::from(read16(tiff.get(ifd..ifd + 2)?)?);
    for index in 0..count.min(1024) {
        let entry = ifd + 2 + index * 12;
        let field = tiff.get(entry..entry + 12)?;
        if read16(field)? != 0x0112 {
            continue;
        }
        if read16(&field[2..4])? != 3 || read32(&field[4..8])? < 1 {
            return None;
        }
        let value = read16(&field[8..10])?;
        if (1..=8).contains(&value) {
            return Some(value as u8);
        }
        return None;
    }
    None
}

/// Builds a tiny EXIF payload containing only IFD0 Orientation (big-endian).
fn minimal_orientation_payload(with_exif_prefix: bool, orientation: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(38);
    if with_exif_prefix {
        out.extend_from_slice(b"Exif\0\0");
    }
    out.extend_from_slice(b"MM\0*");
    out.extend_from_slice(&8u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0x0112u16.to_be_bytes());
    out.extend_from_slice(&3u16.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(&[0, orientation, 0, 0]);
    out.extend_from_slice(&0u32.to_be_bytes());
    out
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

    fn png_with_text(text: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&PNG[..33]); // signature + IHDR
        out.extend_from_slice(&(text.len() as u32).to_be_bytes());
        out.extend_from_slice(b"tEXt");
        out.extend_from_slice(text);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&PNG[33..]);
        out
    }

    #[test]
    fn strips_png_text_chunks() {
        let dirty = png_with_text(b"Comment\0secret");
        assert_eq!(strip("image/png", &dirty), PNG);
        assert_eq!(strip("image/png", PNG), PNG);
    }

    fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF, marker];
        out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn exif_payload(orientation: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"Exif\0\0");
        out.extend_from_slice(b"II*\0");
        out.extend_from_slice(&8u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&0x0112u16.to_le_bytes());
        out.extend_from_slice(&3u16.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&orientation.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    fn dirty_jpeg(orientation: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        out.extend_from_slice(&jpeg_segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0"));
        out.extend_from_slice(&jpeg_segment(0xE1, &exif_payload(orientation)));
        out.extend_from_slice(&jpeg_segment(
            0xE1,
            b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>",
        ));
        out.extend_from_slice(&jpeg_segment(0xFE, b"secret comment"));
        out.extend_from_slice(&jpeg_segment(0xDB, &[0u8; 65]));
        out.extend_from_slice(&jpeg_segment(0xDA, &[0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]));
        out.extend_from_slice(&[0x12, 0x34, 0xFF, 0x00, 0x56, 0xFF, 0xD0, 0x78]);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out.extend_from_slice(b"TRAILING");
        out
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn strips_jpeg_metadata_and_keeps_orientation() {
        let dirty = dirty_jpeg(6);
        let clean = strip("image/jpeg", &dirty);
        assert!(clean.starts_with(&[0xFF, 0xD8]));
        assert!(clean.ends_with(&[0xFF, 0xD9]));
        assert!(contains(&clean, b"JFIF"));
        assert!(!contains(&clean, b"secret comment"));
        assert!(!contains(&clean, b"xmpmeta"));
        assert!(!contains(&clean, b"TRAILING"));
        // Scan data, including the stuffed 0xFF00, is preserved.
        assert!(contains(
            &clean,
            &[0x34, 0xFF, 0x00, 0x56, 0xFF, 0xD0, 0x78]
        ));
        // Orientation 6 survives in a minimal APP1 segment.
        let app1 = &minimal_orientation_payload(true, 6);
        assert!(contains(&clean, app1));
    }

    #[test]
    fn jpeg_orientation_one_is_removed_entirely() {
        let clean = strip("image/jpeg", &dirty_jpeg(1));
        assert!(!clean.windows(2).any(|w| w == [0xFF, 0xE1]));
        assert!(!contains(&clean, b"Exif"));
    }

    fn webp_chunk(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn dirty_webp(orientation: Option<u16>) -> Vec<u8> {
        let mut body = Vec::new();
        let mut vp8x = vec![0u8; 10];
        vp8x[0] = 0x20 | 0x08 | 0x04; // ICC + EXIF + XMP
        body.extend_from_slice(&webp_chunk(b"VP8X", &vp8x));
        body.extend_from_slice(&webp_chunk(b"VP8L", &[0x2F, 0x00, 0x00, 0x00, 0x00]));
        body.extend_from_slice(&webp_chunk(b"ICCP", b"profile"));
        if let Some(orientation) = orientation {
            body.extend_from_slice(&webp_chunk(b"EXIF", &exif_payload(orientation)));
        }
        body.extend_from_slice(&webp_chunk(b"XMP ", b"<x:xmpmeta/>"));
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&body);
        out
    }

    fn webp_chunks(data: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        let mut chunks = Vec::new();
        let mut pos = 12;
        while pos + 8 <= data.len() {
            let fourcc: [u8; 4] = data[pos..pos + 4].try_into().unwrap();
            let size = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let payload = data[pos + 8..pos + 8 + size].to_vec();
            chunks.push((fourcc, payload));
            pos += 8 + size + (size & 1);
        }
        assert_eq!(pos, data.len());
        let riff_size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
        assert_eq!(riff_size, data.len() - 8);
        chunks
    }

    #[test]
    fn strips_webp_metadata_and_keeps_orientation() {
        let clean = strip("image/webp", &dirty_webp(Some(3)));
        let chunks = webp_chunks(&clean);
        let names: Vec<&[u8]> = chunks.iter().map(|(name, _)| &name[..]).collect();
        assert!(names.contains(&&b"VP8X"[..]));
        assert!(names.contains(&&b"VP8L"[..]));
        assert!(!names.contains(&&b"ICCP"[..]));
        assert!(!names.contains(&&b"XMP "[..]));
        let vp8x = &chunks.iter().find(|(name, _)| name == b"VP8X").unwrap().1;
        assert_eq!(vp8x[0] & (0x20 | 0x04), 0);
        assert_ne!(vp8x[0] & 0x08, 0);
        let exif = &chunks.iter().find(|(name, _)| name == b"EXIF").unwrap().1;
        assert_eq!(exif, &minimal_orientation_payload(true, 3));
    }

    #[test]
    fn strips_webp_without_orientation_fully() {
        let clean = strip("image/webp", &dirty_webp(None));
        let chunks = webp_chunks(&clean);
        assert!(!chunks.iter().any(|(name, _)| name == b"EXIF"));
        assert!(!chunks.iter().any(|(name, _)| name == b"XMP "));
        assert!(!chunks.iter().any(|(name, _)| name == b"ICCP"));
        let vp8x = &chunks.iter().find(|(name, _)| name == b"VP8X").unwrap().1;
        assert_eq!(vp8x[0] & (0x20 | 0x08 | 0x04), 0);
    }

    fn dirty_gif() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"GIF89a");
        out.extend_from_slice(&[1, 0, 1, 0, 0x80, 0, 0]); // 1x1, global table 2 entries
        out.extend_from_slice(&[0; 6]); // global color table
                                        // Comment extension with secret text.
        out.extend_from_slice(&[0x21, 0xFE, 6]);
        out.extend_from_slice(b"secret");
        out.push(0);
        // NETSCAPE looping extension (must stay).
        out.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        out.extend_from_slice(b"NETSCAPE2.0");
        out.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
        // XMP application extension (must go).
        out.extend_from_slice(&[0x21, 0xFF, 0x0B]);
        out.extend_from_slice(b"XMP DataXMP");
        out.extend_from_slice(&[0x04]);
        out.extend_from_slice(b"meta");
        out.push(0);
        // Graphic control extension (must stay).
        out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00]);
        // Image descriptor + LZW data.
        out.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
        out.extend_from_slice(&[0x02, 0x02, 0x4C, 0x01, 0x00]);
        out.push(0x3B);
        out.extend_from_slice(b"TRAILING");
        out
    }

    #[test]
    fn strips_gif_comments_and_xmp() {
        let clean = strip("image/gif", &dirty_gif());
        assert!(clean.starts_with(b"GIF89a"));
        assert!(clean.ends_with(&[0x3B]));
        assert!(!contains(&clean, b"secret"));
        assert!(!contains(&clean, b"XMP DataXMP"));
        assert!(!contains(&clean, b"TRAILING"));
        assert!(contains(&clean, b"NETSCAPE2.0"));
        assert!(contains(&clean, &[0x21, 0xF9]));
        assert!(contains(&clean, &[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]));
    }

    #[test]
    fn unsupported_or_malformed_input_is_left_alone() {
        let raw = b"not an image";
        assert_eq!(strip("image/avif", raw), raw);
        assert_eq!(strip("image/png", raw), raw);
        assert_eq!(strip("image/jpeg", raw), raw);
        assert_eq!(strip("image/webp", raw), raw);
        assert_eq!(strip("image/gif", raw), raw);
    }
}
