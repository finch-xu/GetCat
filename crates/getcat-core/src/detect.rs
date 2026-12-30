//! 根据 Content-Type 与内容采样推断响应体的展示类型。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    Json,
    Xml,
    Html,
    Text,
    Binary,
}

impl ContentKind {
    pub fn editor_language(self) -> &'static str {
        match self {
            ContentKind::Json => "json",
            ContentKind::Xml | ContentKind::Html => "html",
            ContentKind::Text | ContentKind::Binary => "text",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ContentKind::Json => "JSON",
            ContentKind::Xml => "XML",
            ContentKind::Html => "HTML",
            ContentKind::Text => "Text",
            ContentKind::Binary => "Binary",
        }
    }

    pub fn is_text(self) -> bool {
        !matches!(self, ContentKind::Binary)
    }
}

pub const SNIFF_LEN: usize = 8 * 1024;

/// Supported image formats for native GPU preview and dimension inspection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
    Svg,
    Bmp,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            ImageFormat::Png => "PNG",
            ImageFormat::Jpeg => "JPEG",
            ImageFormat::Webp => "WebP",
            ImageFormat::Gif => "GIF",
            ImageFormat::Svg => "SVG",
            ImageFormat::Bmp => "BMP",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            ImageFormat::Png => "image/png",
            ImageFormat::Jpeg => "image/jpeg",
            ImageFormat::Webp => "image/webp",
            ImageFormat::Gif => "image/gif",
            ImageFormat::Svg => "image/svg+xml",
            ImageFormat::Bmp => "image/bmp",
        }
    }

    pub fn is_svg(self) -> bool {
        matches!(self, ImageFormat::Svg)
    }
}

/// Detects whether a response is a previewable image or SVG from its `Content-Type` header and
/// leading bytes. Magic bytes take precedence over mismatched raster `Content-Type` headers so
/// GPUI decodes the true wire format.
pub fn detect_image_format(content_type: Option<&str>, sample: &[u8]) -> Option<ImageFormat> {
    let sample = &sample[..sample.len().min(SNIFF_LEN)];
    let mime = content_type.map(|ct| {
        let lower = ct.to_ascii_lowercase();
        lower.split(';').next().unwrap_or("").trim().to_string()
    });

    if let Some(fmt) = sniff_raster_magic(sample) {
        return Some(fmt);
    }

    if let Some(m) = mime.as_deref() {
        match m {
            "image/png" => return Some(ImageFormat::Png),
            "image/jpeg" | "image/jpg" => return Some(ImageFormat::Jpeg),
            "image/webp" => return Some(ImageFormat::Webp),
            "image/gif" => return Some(ImageFormat::Gif),
            "image/bmp" | "image/x-ms-bmp" => return Some(ImageFormat::Bmp),
            "image/svg+xml" => return Some(ImageFormat::Svg),
            _ => {}
        }
    }

    if sniff_svg(sample) {
        return Some(ImageFormat::Svg);
    }

    None
}

fn sniff_raster_magic(sample: &[u8]) -> Option<ImageFormat> {
    if sample.len() >= 8 && &sample[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some(ImageFormat::Png);
    }
    if sample.len() >= 3 && sample[0] == 0xFF && sample[1] == 0xD8 && sample[2] == 0xFF {
        return Some(ImageFormat::Jpeg);
    }
    if sample.len() >= 6 && (&sample[..6] == b"GIF87a" || &sample[..6] == b"GIF89a") {
        return Some(ImageFormat::Gif);
    }
    if sample.len() >= 12 && &sample[..4] == b"RIFF" && &sample[8..12] == b"WEBP" {
        return Some(ImageFormat::Webp);
    }
    // BMP starts with "BM"; verify reserved bytes and a valid DIB header size so plain text
    // starting with "BM" (e.g. "BMW...") is never misclassified as a bitmap.
    if sample.len() >= 18 && &sample[..2] == b"BM" && sample[6..10] == [0, 0, 0, 0] {
        let dib_size = u32::from_le_bytes([sample[14], sample[15], sample[16], sample[17]]);
        if matches!(dib_size, 12 | 40 | 52 | 56 | 64 | 108 | 124) {
            return Some(ImageFormat::Bmp);
        }
    }
    None
}

fn sniff_svg(sample: &[u8]) -> bool {
    if sample.is_empty() || sample.contains(&0) {
        return false;
    }
    let text = match std::str::from_utf8(sample) {
        Ok(s) => s,
        Err(e) if e.error_len().is_none() => {
            match std::str::from_utf8(&sample[..e.valid_up_to()]) {
                Ok(s) => s,
                Err(_) => return false,
            }
        }
        Err(_) => return false,
    };
    let mut rest = text.trim_start_matches('\u{feff}').trim_start();
    // Skip leading XML prolog, comments, and DOCTYPE declarations before checking root tag.
    loop {
        if rest.starts_with("<?") {
            let Some(end) = rest.find("?>") else {
                return false;
            };
            rest = rest[end + 2..].trim_start();
        } else if rest.starts_with("<!--") {
            let Some(end) = rest.find("-->") else {
                return false;
            };
            rest = rest[end + 3..].trim_start();
        } else if rest.len() >= 9 && rest[..9].eq_ignore_ascii_case("<!doctype") {
            let Some(end) = rest.find('>') else {
                return false;
            };
            rest = rest[end + 1..].trim_start();
        } else {
            break;
        }
    }
    let bytes = rest.as_bytes();
    if bytes.len() < 4 || !bytes[..4].eq_ignore_ascii_case(b"<svg") {
        return false;
    }
    matches!(
        bytes.get(4),
        Some(b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/')
    )
}

/// Extracts `(width, height)` in pixels from an image header or SVG root element without decoding
/// pixel payloads. Returns `None` if the header is truncated, malformed, or lacks dimensions.
pub fn image_dimensions(format: ImageFormat, bytes: &[u8]) -> Option<(u32, u32)> {
    match format {
        ImageFormat::Png => png_dimensions(bytes),
        ImageFormat::Jpeg => jpeg_dimensions(bytes),
        ImageFormat::Gif => gif_dimensions(bytes),
        ImageFormat::Webp => webp_dimensions(bytes),
        ImageFormat::Bmp => bmp_dimensions(bytes),
        ImageFormat::Svg => svg_dimensions(bytes),
    }
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (w > 0 && h > 0).then_some((w, h))
}

fn gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 10 || (&bytes[..6] != b"GIF87a" && &bytes[..6] != b"GIF89a") {
        return None;
    }
    let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
    let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
    (w > 0 && h > 0).then_some((w, h))
}

fn bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 22 || &bytes[..2] != b"BM" {
        return None;
    }
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    let (w, h) = if dib_size == 12 {
        let w = u16::from_le_bytes([bytes[18], bytes[19]]) as u32;
        let h = u16::from_le_bytes([bytes[20], bytes[21]]) as u32;
        (w, h)
    } else if dib_size >= 40 && bytes.len() >= 26 {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        (w, h)
    } else {
        return None;
    };
    (w > 0 && h > 0).then_some((w, h))
}

fn webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 25 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    match &bytes[12..16] {
        b"VP8 " => {
            if bytes.len() < 30 {
                return None;
            }
            // Lossy VP8 keyframe check + 3-byte start code 0x9d 0x01 0x2a.
            if (bytes[20] & 1) != 0 || bytes[23..26] != [0x9d, 0x01, 0x2a] {
                return None;
            }
            let w = (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32;
            let h = (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32;
            (w > 0 && h > 0).then_some((w, h))
        }
        b"VP8L" => {
            if bytes.len() < 25 || bytes[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some((w, h))
        }
        b"VP8X" => {
            if bytes.len() < 30 {
                return None;
            }
            let w = 1 + (bytes[24] as u32 | ((bytes[25] as u32) << 8) | ((bytes[26] as u32) << 16));
            let h = 1 + (bytes[27] as u32 | ((bytes[28] as u32) << 8) | ((bytes[29] as u32) << 16));
            Some((w, h))
        }
        _ => None,
    }
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i < bytes.len() {
        // Seek next 0xFF marker prefix.
        while i < bytes.len() && bytes[i] != 0xFF {
            i += 1;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;

        // End of Image / Start of Scan terminate marker header scanning.
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        // Standalone markers carry no length payload.
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if i + 2 > bytes.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            if seg_len < 7 || i + 7 > bytes.len() {
                return None;
            }
            let h = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let w = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            return (w > 0 && h > 0).then_some((w, h));
        }
        i += seg_len;
    }
    None
}

fn svg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let text = std::str::from_utf8(bytes).ok()?;
    let doc = roxmltree::Document::parse(text).ok()?;
    let root = doc.root_element();
    if !root.tag_name().name().eq_ignore_ascii_case("svg") {
        return None;
    }
    if let (Some(w_attr), Some(h_attr)) = (root.attribute("width"), root.attribute("height"))
        && let (Some(w), Some(h)) = (parse_svg_length(w_attr), parse_svg_length(h_attr))
    {
        return Some((w, h));
    }
    let view_box = root
        .attribute("viewBox")
        .or_else(|| root.attribute("viewbox"))?;
    let mut parts = view_box
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty());
    let _min_x = parts.next()?.parse::<f64>().ok()?;
    let _min_y = parts.next()?.parse::<f64>().ok()?;
    let w = parts.next()?.parse::<f64>().ok()?;
    let h = parts.next()?.parse::<f64>().ok()?;
    if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
        let w = w.round().clamp(1.0, u32::MAX as f64) as u32;
        let h = h.round().clamp(1.0, u32::MAX as f64) as u32;
        Some((w, h))
    } else {
        None
    }
}

fn parse_svg_length(raw: &str) -> Option<u32> {
    let s = raw.trim();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let numeric = s
        .strip_suffix("px")
        .or_else(|| s.strip_suffix("PX"))
        .unwrap_or(s)
        .trim();
    let v = numeric.parse::<f64>().ok()?;
    if v.is_finite() && v > 0.0 {
        Some(v.round().clamp(1.0, u32::MAX as f64) as u32)
    } else {
        None
    }
}

fn strip_utf8_bom_and_ws(bytes: &[u8]) -> &[u8] {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    &bytes[start..]
}

/// Checks whether `sample` (capped to [`SNIFF_LEN`]) is a JSON object or array payload, used to
/// rescue JSON responses mislabeled by servers as `text/html`, `text/plain`, or `*/xml`.
///
/// Only `{...}` and `[...]` containers qualify (bare scalars like `42` or `true` under
/// `text/plain` remain plain text). Complete samples (`< SNIFF_LEN`) must pass full
/// zero-allocation `serde_json` validation so log lines such as `[INFO] started` are never
/// misclassified; truncated `SNIFF_LEN` prefixes must parse cleanly with no syntax error prior to
/// EOF (`Category::Eof`) after consuming at least one valid inner token start.
fn looks_like_json_container(sample: &[u8]) -> bool {
    let is_truncated = sample.len() >= SNIFF_LEN;
    let capped = &sample[..sample.len().min(SNIFF_LEN)];
    if capped.contains(&0) {
        return false;
    }
    let trimmed = strip_utf8_bom_and_ws(capped);
    let Some(&open) = trimmed.first() else {
        return false;
    };
    if open != b'{' && open != b'[' {
        return false;
    }
    if !is_truncated {
        return crate::body::pretty::is_valid_json(trimmed);
    }
    let prefix = crate::body::text::trim_partial_utf8(trimmed);
    let Some(&second) = prefix
        .get(1..)
        .and_then(|rest| rest.iter().find(|b| !b.is_ascii_whitespace()))
    else {
        return false;
    };
    let plausible_second = match open {
        b'{' => matches!(second, b'"' | b'}'),
        b'[' => matches!(
            second,
            b'{' | b'[' | b'"' | b']' | b'-' | b'0'..=b'9' | b't' | b'f' | b'n'
        ),
        _ => false,
    };
    if !plausible_second {
        return false;
    }
    match serde_json::from_slice::<serde::de::IgnoredAny>(prefix) {
        Ok(_) => true,
        Err(err) => err.classify() == serde_json::error::Category::Eof,
    }
}

pub fn detect(content_type: Option<&str>, sample: &[u8]) -> ContentKind {
    if let Some(ct) = content_type {
        let lower = ct.to_ascii_lowercase();
        let mime = lower.split(';').next().unwrap_or("").trim();
        if mime.ends_with("/json") || mime.ends_with("+json") {
            return ContentKind::Json;
        }
        if mime == "text/html" || mime == "application/xhtml+xml" {
            if looks_like_json_container(sample) {
                return ContentKind::Json;
            }
            return ContentKind::Html;
        }
        if mime.ends_with("/xml") || mime.ends_with("+xml") {
            if matches!(mime, "text/xml" | "application/xml") && looks_like_json_container(sample) {
                return ContentKind::Json;
            }
            return ContentKind::Xml;
        }
        if mime.starts_with("text/")
            || matches!(
                mime,
                "application/javascript" | "application/x-www-form-urlencoded"
            )
        {
            if mime == "text/plain" && looks_like_json_container(sample) {
                return ContentKind::Json;
            }
            return ContentKind::Text;
        }
        if mime.starts_with("image/")
            || mime.starts_with("audio/")
            || mime.starts_with("video/")
            || mime.starts_with("font/")
            || matches!(
                mime,
                "application/octet-stream"
                    | "application/pdf"
                    | "application/zip"
                    | "application/gzip"
            )
        {
            return ContentKind::Binary;
        }
    }
    sniff(sample)
}

fn sniff(sample: &[u8]) -> ContentKind {
    let sample = &sample[..sample.len().min(SNIFF_LEN)];
    if sample.is_empty() {
        return ContentKind::Text;
    }
    if sample.contains(&0) {
        return ContentKind::Binary;
    }
    match std::str::from_utf8(sample) {
        Ok(_) => {}
        // error_len() == None 表示在末尾被截断的多字节字符，不算二进制
        Err(e) if e.error_len().is_none() => {}
        Err(_) => return ContentKind::Binary,
    }
    let trimmed = strip_utf8_bom_and_ws(sample);
    match trimmed.first().copied() {
        Some(b'{') | Some(b'[') => ContentKind::Json,
        Some(b'<') => {
            let head =
                String::from_utf8_lossy(&trimmed[..trimmed.len().min(256)]).to_ascii_lowercase();
            if head.contains("<html") || head.contains("<!doctype html") {
                ContentKind::Html
            } else {
                ContentKind::Xml
            }
        }
        _ => ContentKind::Text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_wins() {
        assert_eq!(
            detect(Some("application/json; charset=utf-8"), b"not json"),
            ContentKind::Json
        );
        assert_eq!(
            detect(Some("application/vnd.api+json"), b""),
            ContentKind::Json
        );
        assert_eq!(
            detect(Some("text/html; charset=utf-8"), b""),
            ContentKind::Html
        );
        assert_eq!(
            detect(Some("application/xhtml+xml"), b""),
            ContentKind::Html
        );
        assert_eq!(detect(Some("application/xml"), b""), ContentKind::Xml);
        assert_eq!(detect(Some("image/svg+xml"), b""), ContentKind::Xml);
        assert_eq!(detect(Some("text/plain"), b""), ContentKind::Text);
        assert_eq!(
            detect(Some("application/javascript"), b""),
            ContentKind::Text
        );
        assert_eq!(detect(Some("image/png"), b"\x89PNG"), ContentKind::Binary);
        assert_eq!(
            detect(Some("application/octet-stream"), b"abc"),
            ContentKind::Binary
        );
    }

    #[test]
    fn sniffs_when_content_type_missing_or_generic() {
        assert_eq!(detect(None, b"  {\"a\":1}"), ContentKind::Json);
        assert_eq!(detect(None, b"[1,2]"), ContentKind::Json);
        assert_eq!(
            detect(None, b"<?xml version=\"1.0\"?><r/>"),
            ContentKind::Xml
        );
        assert_eq!(detect(None, b"<!DOCTYPE html><html>"), ContentKind::Html);
        assert_eq!(detect(None, b"plain words"), ContentKind::Text);
        assert_eq!(
            detect(Some("application/unknown"), b"{\"x\":1}"),
            ContentKind::Json
        );
    }

    #[test]
    fn binary_detection() {
        assert_eq!(detect(None, b"abc\0def"), ContentKind::Binary);
        assert_eq!(detect(None, &[0xFF, 0xFE, 0x00, 0x01]), ContentKind::Binary);
        // 采样边界截断了多字节字符：不算二进制
        let mut s = b"hello ".to_vec();
        s.extend_from_slice(&"é".as_bytes()[..1]);
        assert_eq!(detect(None, &s), ContentKind::Text);
        assert_eq!(detect(None, b""), ContentKind::Text);
    }

    #[test]
    fn rescues_valid_json_containers_under_mislabeled_text_or_markup_headers() {
        assert_eq!(
            detect(
                Some("text/html; charset=utf-8"),
                "{\"code\":\"1\",\"city\":\"北京\"}".as_bytes()
            ),
            ContentKind::Json
        );
        assert_eq!(
            detect(Some("application/xhtml+xml"), b"  [\n  {\"id\": 1}\n]"),
            ContentKind::Json
        );
        assert_eq!(
            detect(Some("text/plain; charset=utf-8"), br#"{"ok":true}"#),
            ContentKind::Json
        );
        assert_eq!(
            detect(Some("application/xml"), br#"{"error":"bad header"}"#),
            ContentKind::Json
        );
        assert_eq!(detect(Some("text/xml"), br#"[{"a":1}]"#), ContentKind::Json);
        assert_eq!(
            detect(Some("text/html"), b"\xEF\xBB\xBF{\"a\":1}"),
            ContentKind::Json
        );
        assert_eq!(detect(None, b"\xEF\xBB\xBF{\"a\":1}"), ContentKind::Json);

        // Large valid JSON (> SNIFF_LEN) with multi-byte UTF-8 straddling the SNIFF_LEN cut.
        let mut big = String::from("{\"prefix\":\"");
        big.push_str(&"a".repeat(SNIFF_LEN - big.len() - 1));
        big.push_str("北京\",\"tail\":true}");
        assert!(big.len() > SNIFF_LEN);
        assert_eq!(
            detect(
                Some("text/html; charset=utf-8"),
                &big.as_bytes()[..SNIFF_LEN]
            ),
            ContentKind::Json
        );

        // Negative cases that must NOT be misclassified as JSON.
        assert_eq!(
            detect(Some("text/plain"), b"[INFO] 2026-12-30 server started\n"),
            ContentKind::Text
        );
        let mut big_log = String::from("[2026-12-30 12:00:00] INFO server started\n");
        while big_log.len() <= SNIFF_LEN {
            big_log.push_str("[2026-12-30 12:00:01] INFO heartbeat ok\n");
        }
        assert_eq!(
            detect(Some("text/plain"), &big_log.as_bytes()[..SNIFF_LEN]),
            ContentKind::Text
        );
        assert_eq!(
            detect(Some("text/html"), b"{not valid json}"),
            ContentKind::Html
        );
        assert_eq!(detect(Some("text/plain"), b"42"), ContentKind::Text);
        assert_eq!(detect(Some("text/plain"), b"true"), ContentKind::Text);
        assert_eq!(detect(Some("text/markdown"), b"[1]"), ContentKind::Text);
        assert_eq!(
            detect(Some("application/javascript"), b"[1, 2]"),
            ContentKind::Text
        );
        assert_eq!(detect(Some("text/csv"), b"[1, 2]"), ContentKind::Text);
    }

    #[test]
    fn editor_language_mapping() {
        assert_eq!(ContentKind::Json.editor_language(), "json");
        assert_eq!(ContentKind::Html.editor_language(), "html");
        assert_eq!(ContentKind::Xml.editor_language(), "html");
        assert_eq!(ContentKind::Text.editor_language(), "text");
        assert!(!ContentKind::Binary.is_text());
    }

    #[test]
    fn labels_are_user_facing() {
        assert_eq!(ContentKind::Json.label(), "JSON");
        assert_eq!(ContentKind::Text.label(), "Text");
        assert_eq!(ContentKind::Binary.label(), "Binary");
    }

    #[test]
    fn detects_image_formats_from_mime_and_magic() {
        let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
        assert_eq!(
            detect_image_format(Some("image/png"), png),
            Some(ImageFormat::Png)
        );
        assert_eq!(
            detect_image_format(Some("application/octet-stream"), png),
            Some(ImageFormat::Png)
        );
        // Magic wins when server mislabels Content-Type.
        assert_eq!(
            detect_image_format(Some("image/jpeg"), png),
            Some(ImageFormat::Png)
        );

        let jpeg = b"\xFF\xD8\xFF\xE0\x00\x10JFIF";
        assert_eq!(detect_image_format(None, jpeg), Some(ImageFormat::Jpeg));

        let gif = b"GIF89a\x01\x00\x01\x00";
        assert_eq!(detect_image_format(None, gif), Some(ImageFormat::Gif));

        let webp = b"RIFF\x24\x00\x00\x00WEBPVP8 ";
        assert_eq!(detect_image_format(None, webp), Some(ImageFormat::Webp));

        let mut bmp = [0u8; 26];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        assert_eq!(detect_image_format(None, &bmp), Some(ImageFormat::Bmp));
        // Plain text starting with "BM" must NOT be classified as BMP.
        assert_eq!(
            detect_image_format(Some("text/plain"), b"BMW 330i sedan specification"),
            None
        );

        let svg = b"<?xml version=\"1.0\"?>\n<!-- icon --><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert_eq!(
            detect_image_format(Some("image/svg+xml; charset=utf-8"), svg),
            Some(ImageFormat::Svg)
        );
        assert_eq!(
            detect_image_format(Some("application/xml"), svg),
            Some(ImageFormat::Svg)
        );
        assert_eq!(detect_image_format(None, svg), Some(ImageFormat::Svg));
        assert_eq!(detect_image_format(None, b"<svgx/>"), None);
        assert_eq!(detect_image_format(Some("application/json"), b"{}"), None);
    }

    #[test]
    fn parses_dimensions_for_all_supported_image_formats() {
        // PNG 320x240
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&320u32.to_be_bytes());
        png.extend_from_slice(&240u32.to_be_bytes());
        assert_eq!(image_dimensions(ImageFormat::Png, &png), Some((320, 240)));

        // GIF 64x32
        let mut gif = Vec::from(&b"GIF89a"[..]);
        gif.extend_from_slice(&64u16.to_le_bytes());
        gif.extend_from_slice(&32u16.to_le_bytes());
        assert_eq!(image_dimensions(ImageFormat::Gif, &gif), Some((64, 32)));

        // BMP top-down (negative height) 800x600
        let mut bmp = [0u8; 26];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&800i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-600i32).to_le_bytes());
        assert_eq!(image_dimensions(ImageFormat::Bmp, &bmp), Some((800, 600)));

        // JPEG SOF0 1024x768 after an APP0 segment
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00];
        jpeg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        jpeg.extend_from_slice(&768u16.to_be_bytes());
        jpeg.extend_from_slice(&1024u16.to_be_bytes());
        jpeg.extend_from_slice(&[0x03, 0x01, 0x11, 0x00]);
        assert_eq!(
            image_dimensions(ImageFormat::Jpeg, &jpeg),
            Some((1024, 768))
        );

        // WebP VP8L 128x96
        let bits: u32 = (128 - 1) | ((96 - 1) << 14);
        let mut webp_l = Vec::from(&b"RIFF\x00\x00\x00\x00WEBPVP8L\x00\x00\x00\x00"[..]);
        webp_l.push(0x2F);
        webp_l.extend_from_slice(&bits.to_le_bytes());
        assert_eq!(
            image_dimensions(ImageFormat::Webp, &webp_l),
            Some((128, 96))
        );

        // WebP VP8X 1920x1080
        let mut webp_x = vec![0u8; 30];
        webp_x[0..4].copy_from_slice(b"RIFF");
        webp_x[8..16].copy_from_slice(b"WEBPVP8X");
        let w_m1 = 1920u32 - 1;
        let h_m1 = 1080u32 - 1;
        webp_x[24] = (w_m1 & 0xFF) as u8;
        webp_x[25] = ((w_m1 >> 8) & 0xFF) as u8;
        webp_x[26] = ((w_m1 >> 16) & 0xFF) as u8;
        webp_x[27] = (h_m1 & 0xFF) as u8;
        webp_x[28] = ((h_m1 >> 8) & 0xFF) as u8;
        webp_x[29] = ((h_m1 >> 16) & 0xFF) as u8;
        assert_eq!(
            image_dimensions(ImageFormat::Webp, &webp_x),
            Some((1920, 1080))
        );

        // SVG explicit width/height and viewBox fallback
        let svg_wh = br#"<svg xmlns="http://www.w3.org/2000/svg" width="48px" height="24"></svg>"#;
        assert_eq!(image_dimensions(ImageFormat::Svg, svg_wh), Some((48, 24)));
        let svg_vb = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 128"></svg>"#;
        assert_eq!(image_dimensions(ImageFormat::Svg, svg_vb), Some((256, 128)));

        // Truncated or malformed headers return None without panicking.
        assert_eq!(image_dimensions(ImageFormat::Png, b"\x89PNG"), None);
        assert_eq!(image_dimensions(ImageFormat::Jpeg, b"\xFF\xD8\xFF"), None);
        assert_eq!(image_dimensions(ImageFormat::Gif, b"GIF89a"), None);
        assert_eq!(image_dimensions(ImageFormat::Webp, b"RIFF1234WEBP"), None);
        assert_eq!(image_dimensions(ImageFormat::Bmp, b"BM"), None);
        assert_eq!(image_dimensions(ImageFormat::Svg, b"<not-xml"), None);
    }
}
