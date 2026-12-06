//! File names for "save response body to file".
//!
//! GPUI's save dialog only takes a directory and a suggested name — it cannot set a default
//! extension or file-type filter on any platform. So the suggestion has to carry the right
//! extension, and [`resolve_save_path`] puts it back if the user typed a name without one.

use crate::detect::{ContentKind, SNIFF_LEN, detect};
use crate::model::ResponseMeta;
use percent_encoding::percent_decode_str;
use std::path::{Path, PathBuf};

/// Byte budget for a suggested name: well under the 255-byte limit of common file systems,
/// leaving room for the dialog's own `(1)` suffixes and atomic-write temp names.
const MAX_NAME_BYTES: usize = 200;

/// Exact MIME type → canonical extension. Checked before suffix rules so that e.g.
/// `image/svg+xml` becomes `svg`, not `xml`.
const MIME_EXTENSIONS: &[(&str, &str)] = &[
    // Structured text
    ("application/json", "json"),
    ("text/json", "json"),
    ("application/x-ndjson", "ndjson"),
    ("application/ndjson", "ndjson"),
    ("application/jsonl", "jsonl"),
    ("application/xml", "xml"),
    ("text/xml", "xml"),
    ("text/html", "html"),
    ("application/xhtml+xml", "html"),
    ("text/css", "css"),
    ("text/csv", "csv"),
    ("application/csv", "csv"),
    ("text/tab-separated-values", "tsv"),
    ("text/markdown", "md"),
    ("text/x-markdown", "md"),
    ("text/javascript", "js"),
    ("application/javascript", "js"),
    ("application/x-javascript", "js"),
    ("application/ecmascript", "js"),
    ("application/yaml", "yaml"),
    ("application/x-yaml", "yaml"),
    ("text/yaml", "yaml"),
    ("text/x-yaml", "yaml"),
    ("application/toml", "toml"),
    ("application/sql", "sql"),
    ("application/graphql", "graphql"),
    ("text/calendar", "ics"),
    ("text/vcard", "vcf"),
    ("application/rtf", "rtf"),
    ("text/rtf", "rtf"),
    ("application/x-www-form-urlencoded", "txt"),
    ("text/event-stream", "txt"),
    ("application/x-pem-file", "pem"),
    // Images
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/jpg", "jpg"),
    ("image/pjpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("image/svg+xml", "svg"),
    ("image/x-icon", "ico"),
    ("image/vnd.microsoft.icon", "ico"),
    ("image/bmp", "bmp"),
    ("image/x-ms-bmp", "bmp"),
    ("image/tiff", "tiff"),
    ("image/avif", "avif"),
    ("image/heic", "heic"),
    ("image/heif", "heif"),
    // Audio / video
    ("audio/mpeg", "mp3"),
    ("audio/mp3", "mp3"),
    ("audio/wav", "wav"),
    ("audio/x-wav", "wav"),
    ("audio/wave", "wav"),
    ("audio/ogg", "ogg"),
    ("audio/opus", "opus"),
    ("audio/aac", "aac"),
    ("audio/flac", "flac"),
    ("audio/x-flac", "flac"),
    ("audio/mp4", "m4a"),
    ("audio/x-m4a", "m4a"),
    ("audio/webm", "weba"),
    ("audio/midi", "mid"),
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("video/ogg", "ogv"),
    ("video/quicktime", "mov"),
    ("video/x-msvideo", "avi"),
    ("video/x-matroska", "mkv"),
    ("video/mpeg", "mpeg"),
    ("video/mp2t", "ts"),
    ("application/vnd.apple.mpegurl", "m3u8"),
    ("application/x-mpegurl", "m3u8"),
    // Fonts
    ("font/woff", "woff"),
    ("font/woff2", "woff2"),
    ("font/ttf", "ttf"),
    ("font/otf", "otf"),
    ("application/font-woff", "woff"),
    ("application/x-font-ttf", "ttf"),
    // Documents
    ("application/pdf", "pdf"),
    ("application/msword", "doc"),
    ("application/vnd.ms-excel", "xls"),
    ("application/vnd.ms-powerpoint", "ppt"),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "docx",
    ),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "xlsx",
    ),
    (
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "pptx",
    ),
    ("application/vnd.oasis.opendocument.text", "odt"),
    ("application/vnd.oasis.opendocument.spreadsheet", "ods"),
    ("application/vnd.oasis.opendocument.presentation", "odp"),
    ("application/epub+zip", "epub"),
    // Archives / binaries
    ("application/zip", "zip"),
    ("application/x-zip-compressed", "zip"),
    ("application/gzip", "gz"),
    ("application/x-gzip", "gz"),
    ("application/x-tar", "tar"),
    ("application/x-bzip2", "bz2"),
    ("application/x-xz", "xz"),
    ("application/zstd", "zst"),
    ("application/x-7z-compressed", "7z"),
    ("application/vnd.rar", "rar"),
    ("application/x-rar-compressed", "rar"),
    ("application/java-archive", "jar"),
    ("application/vnd.android.package-archive", "apk"),
    ("application/wasm", "wasm"),
    ("application/vnd.sqlite3", "sqlite"),
    ("application/x-sqlite3", "sqlite"),
    ("application/x-protobuf", "pb"),
    ("application/protobuf", "pb"),
    ("application/x-x509-ca-cert", "crt"),
    ("application/pkix-cert", "cer"),
    ("application/x-pkcs12", "p12"),
];

/// Spellings that mean the same type as a canonical extension in [`MIME_EXTENSIONS`].
const EXTENSION_ALIASES: &[(&str, &str)] = &[
    ("jpeg", "jpg"),
    ("jpe", "jpg"),
    ("htm", "html"),
    ("xhtml", "html"),
    ("yml", "yaml"),
    ("tif", "tiff"),
    ("mjs", "js"),
    ("cjs", "js"),
    ("tgz", "gz"),
    ("markdown", "md"),
    ("text", "txt"),
    ("log", "txt"),
];

/// Extensions trusted from a URL path even though no MIME type above maps to them.
const OTHER_KNOWN_EXTENSIONS: &[&str] = &[
    "txt",
    "bin",
    "ps",
    "exe",
    "msi",
    "dmg",
    "pkg",
    "deb",
    "rpm",
    "appimage",
    "iso",
    "img",
    "sh",
    "ps1",
    "bat",
    "py",
    "rb",
    "go",
    "rs",
    "java",
    "kt",
    "c",
    "h",
    "cpp",
    "hpp",
    "cs",
    "ts",
    "tsx",
    "jsx",
    "vue",
    "php",
    "ini",
    "conf",
    "cfg",
    "properties",
    "proto",
    "har",
    "key",
    "p7b",
    "pfx",
    "jks",
    "pdb",
    "dll",
    "so",
    "dylib",
];

/// Windows device names that cannot be used as a file stem, whatever the extension.
const RESERVED_STEMS: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Suggested file name for saving a response body. In order of preference:
/// the server's `Content-Disposition` file name, the final URL's file name (only when its
/// extension agrees with the content), then `response-<stamp>.<ext>`.
///
/// `stamp` is supplied by the caller (local time in the app) so this stays pure.
pub fn suggested_name(meta: &ResponseMeta, head: &[u8], stamp: &str) -> String {
    let head = &head[..head.len().min(SNIFF_LEN)];
    let ext = extension_for(meta.content_type.as_deref(), head);
    let from_disposition = header(meta, "content-disposition")
        .and_then(disposition_file_name)
        .and_then(|raw| sanitize(&raw));
    if let Some(name) = from_disposition {
        return finish(name, ext);
    }
    let from_url = meta
        .connection
        .as_deref()
        .and_then(|c| url_file_name(&c.final_url, ext));
    if let Some(name) = from_url {
        return finish(name, ext);
    }
    format!("response-{stamp}.{ext}")
}

/// Best extension for a body: MIME table, then magic bytes for missing / generic types,
/// then the coarse [`ContentKind`] sniff. Always returns something (`bin` at worst).
pub fn extension_for(content_type: Option<&str>, head: &[u8]) -> &'static str {
    if let Some(ext) = content_type.and_then(mime_extension) {
        return ext;
    }
    if let Some(ext) = magic_extension(head) {
        return ext;
    }
    match detect(content_type, head) {
        ContentKind::Json => "json",
        ContentKind::Xml => "xml",
        ContentKind::Html => "html",
        ContentKind::Text => "txt",
        ContentKind::Binary => "bin",
    }
}

/// Final save path for what the user picked in the dialog. When the chosen name has no
/// extension, the suggestion's extension is appended — unless that would land on an existing
/// file: the dialog only confirmed overwriting the name the user saw, so in that case the
/// chosen path is kept as-is.
pub fn resolve_save_path(chosen: PathBuf, suggested: &str) -> PathBuf {
    let Some(ext) = Path::new(suggested)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
    else {
        return chosen;
    };
    if chosen.extension().is_some_and(|e| !e.is_empty()) {
        return chosen;
    }
    let Some(name) = chosen.file_name().and_then(|n| n.to_str()) else {
        return chosen;
    };
    // `data.` has an empty extension; don't produce `data..json`
    let stem = name.trim_end_matches('.');
    if stem.is_empty() {
        return chosen;
    }
    let candidate = chosen.with_file_name(format!("{stem}.{ext}"));
    if candidate.symlink_metadata().is_ok() {
        return chosen;
    }
    candidate
}

fn header<'a>(meta: &'a ResponseMeta, name: &str) -> Option<&'a str> {
    meta.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn mime_extension(content_type: &str) -> Option<&'static str> {
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if let Some((_, ext)) = MIME_EXTENSIONS.iter().find(|(m, _)| *m == mime) {
        return Some(ext);
    }
    if mime.ends_with("+json") {
        Some("json")
    } else if mime.ends_with("+xml") {
        Some("xml")
    } else if mime.ends_with("+zip") {
        Some("zip")
    } else if mime.starts_with("text/") {
        Some("txt")
    } else {
        None
    }
}

fn magic_extension(head: &[u8]) -> Option<&'static str> {
    const SIGNATURES: &[(&[u8], &str)] = &[
        (b"\x89PNG\r\n\x1a\n", "png"),
        (b"\xFF\xD8\xFF", "jpg"),
        (b"GIF87a", "gif"),
        (b"GIF89a", "gif"),
        (b"%PDF-", "pdf"),
        (b"PK\x03\x04", "zip"),
        (b"PK\x05\x06", "zip"),
        (b"\x1F\x8B", "gz"),
        (b"BZh", "bz2"),
        (b"\xFD7zXZ\0", "xz"),
        (b"\x28\xB5\x2F\xFD", "zst"),
        (b"7z\xBC\xAF\x27\x1C", "7z"),
        (b"Rar!\x1A\x07", "rar"),
        (b"\0asm", "wasm"),
        (b"SQLite format 3\0", "sqlite"),
        (b"wOFF", "woff"),
        (b"wOF2", "woff2"),
        (b"OggS", "ogg"),
        (b"fLaC", "flac"),
        (b"ID3", "mp3"),
        (b"\x1A\x45\xDF\xA3", "webm"),
        (b"\0\0\x01\0", "ico"),
        (b"II*\0", "tiff"),
        (b"MM\0*", "tiff"),
        (b"%!PS", "ps"),
        (b"{\\rtf", "rtf"),
    ];
    if let Some((_, ext)) = SIGNATURES.iter().find(|(sig, _)| head.starts_with(sig)) {
        return Some(ext);
    }
    if head.len() >= 12 && head.starts_with(b"RIFF") {
        match &head[8..12] {
            b"WEBP" => return Some("webp"),
            b"WAVE" => return Some("wav"),
            b"AVI " => return Some("avi"),
            _ => {}
        }
    }
    // ISO base media: `....ftyp<brand>`
    if head.len() >= 12 && &head[4..8] == b"ftyp" {
        return Some(match &head[8..12] {
            b"heic" | b"heix" | b"mif1" | b"msf1" => "heic",
            b"avif" | b"avis" => "avif",
            b"qt  " => "mov",
            b"M4A " => "m4a",
            _ => "mp4",
        });
    }
    None
}

/// The file name a `Content-Disposition` header carries (RFC 6266): `filename*` (RFC 5987)
/// wins over `filename`. Not sanitized yet.
fn disposition_file_name(value: &str) -> Option<String> {
    let mut plain = None;
    let mut extended = None;
    for (key, val) in disposition_params(value) {
        if key.eq_ignore_ascii_case("filename*") {
            extended = extended.or_else(|| decode_ext_value(&val));
        } else if key.eq_ignore_ascii_case("filename") {
            plain = plain.or(Some(val));
        }
    }
    extended.or_else(|| {
        // Many backends percent-encode the plain parameter instead of using `filename*`
        plain.map(|p| {
            if p.contains('%') {
                match percent_decode_str(&p).decode_utf8() {
                    Ok(decoded) => decoded.into_owned(),
                    Err(_) => p,
                }
            } else {
                p
            }
        })
    })
}

/// `type; k=v; k="quoted \" value"` → `[(k, v)]`, skipping the disposition type.
fn disposition_params(value: &str) -> Vec<(String, String)> {
    let mut params = Vec::new();
    let mut chars = value.chars().peekable();
    // Skip the disposition type
    for c in chars.by_ref() {
        if c == ';' {
            break;
        }
    }
    loop {
        let key: String = chars
            .by_ref()
            .take_while(|&c| c != '=' && c != ';')
            .collect();
        let key = key.trim().to_string();
        if key.is_empty() && chars.peek().is_none() {
            break;
        }
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let mut val = String::new();
        if chars.peek() == Some(&'"') {
            chars.next();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        if let Some(escaped) = chars.next() {
                            val.push(escaped);
                        }
                    }
                    '"' => break,
                    c => val.push(c),
                }
            }
            // Drop anything between the closing quote and the next `;`
            for c in chars.by_ref() {
                if c == ';' {
                    break;
                }
            }
        } else {
            for c in chars.by_ref() {
                if c == ';' {
                    break;
                }
                val.push(c);
            }
            val = val.trim().to_string();
        }
        if !key.is_empty() {
            params.push((key, val));
        }
        if chars.peek().is_none() {
            break;
        }
    }
    params
}

/// RFC 5987 `charset'language'pct-encoded`.
fn decode_ext_value(value: &str) -> Option<String> {
    let mut parts = value.splitn(3, '\'');
    let charset = parts.next()?;
    let _language = parts.next()?;
    let encoded = parts.next()?;
    let bytes: Vec<u8> = percent_decode_str(encoded).collect();
    if charset.eq_ignore_ascii_case("iso-8859-1") || charset.eq_ignore_ascii_case("latin1") {
        Some(bytes.into_iter().map(char::from).collect())
    } else {
        String::from_utf8(bytes).ok()
    }
}

/// Last path segment of `url` when it has an extension we recognize and that agrees with the
/// body's extension. A generic body type (`bin` / `txt`) accepts any recognized extension,
/// since the URL is then the better hint.
fn url_file_name(url: &str, content_ext: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let segment = parsed.path_segments()?.rev().find(|s| !s.is_empty())?;
    let decoded = percent_decode_str(segment).decode_utf8().ok()?;
    let name = sanitize(&decoded)?;
    let (_, ext) = name.rsplit_once('.')?;
    let ext = canonical_extension(&ext.to_ascii_lowercase())?;
    let generic = matches!(content_ext, "bin" | "txt");
    (ext == content_ext || generic).then_some(name)
}

/// Canonical spelling of a recognized extension, or None when we don't know it.
fn canonical_extension(ext: &str) -> Option<&'static str> {
    if let Some((_, canonical)) = EXTENSION_ALIASES.iter().find(|(a, _)| *a == ext) {
        return Some(canonical);
    }
    MIME_EXTENSIONS
        .iter()
        .map(|(_, e)| *e)
        .chain(OTHER_KNOWN_EXTENSIONS.iter().copied())
        .find(|e| *e == ext)
}

/// Make a server-provided name safe to offer in a save dialog on all three platforms:
/// basename only (no `../`), no characters Windows forbids, no leading dots (hidden files)
/// or trailing dots / spaces (silently stripped by Windows), no device names.
fn sanitize(raw: &str) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if trimmed.is_empty() {
        return None;
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed).trim_end();
    if RESERVED_STEMS.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        return Some(format!("_{trimmed}"));
    }
    Some(trimmed.to_string())
}

/// Append `ext` when `name` has none, then fit it into [`MAX_NAME_BYTES`] keeping the
/// extension intact.
fn finish(name: String, ext: &str) -> String {
    let name = if name.contains('.') {
        name
    } else {
        format!("{name}.{ext}")
    };
    if name.len() <= MAX_NAME_BYTES {
        return name;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if ext.len() <= 16 => (stem, Some(ext)),
        _ => (name.as_str(), None),
    };
    let budget = MAX_NAME_BYTES - ext.map_or(0, |e| e.len() + 1);
    let mut cut = budget.min(stem.len());
    while !stem.is_char_boundary(cut) {
        cut -= 1;
    }
    match ext {
        Some(ext) => format!("{}.{ext}", &stem[..cut]),
        None => stem[..cut].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ConnectionInfo;
    use std::path::Path;

    const STAMP: &str = "20261206-153012";

    fn meta(
        content_type: Option<&str>,
        headers: &[(&str, &str)],
        url: Option<&str>,
    ) -> ResponseMeta {
        ResponseMeta {
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            content_type: content_type.map(str::to_string),
            connection: url.map(|u| {
                Box::new(ConnectionInfo {
                    final_url: u.into(),
                    ..Default::default()
                })
            }),
            ..Default::default()
        }
    }

    fn name(
        content_type: Option<&str>,
        headers: &[(&str, &str)],
        url: Option<&str>,
        head: &[u8],
    ) -> String {
        suggested_name(&meta(content_type, headers, url), head, STAMP)
    }

    #[test]
    fn extension_from_mime_type() {
        let cases = [
            ("application/json; charset=utf-8", "json"),
            ("application/problem+json", "json"),
            ("application/xml", "xml"),
            ("image/svg+xml", "svg"),
            ("text/html", "html"),
            ("text/csv", "csv"),
            ("text/plain", "txt"),
            ("text/x-unknown", "txt"),
            ("application/javascript", "js"),
            ("application/x-yaml", "yaml"),
            ("IMAGE/PNG", "png"),
            ("image/jpeg", "jpg"),
            ("application/pdf", "pdf"),
            ("application/zip", "zip"),
            (
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                "xlsx",
            ),
            ("audio/mpeg", "mp3"),
            ("video/mp4", "mp4"),
            ("font/woff2", "woff2"),
            ("application/wasm", "wasm"),
        ];
        for (ct, ext) in cases {
            assert_eq!(extension_for(Some(ct), b""), ext, "{ct}");
        }
    }

    #[test]
    fn generic_or_missing_type_sniffs_magic_bytes() {
        let cases: [(&[u8], &str); 8] = [
            (b"\x89PNG\r\n\x1a\n....", "png"),
            (b"\xFF\xD8\xFF\xE0", "jpg"),
            (b"GIF89a", "gif"),
            (b"RIFF\0\0\0\0WEBPVP8 ", "webp"),
            (b"%PDF-1.7", "pdf"),
            (b"PK\x03\x04", "zip"),
            (b"\x1F\x8B\x08", "gz"),
            (b"\0\0\0\x18ftypmp42", "mp4"),
        ];
        for (head, ext) in cases {
            assert_eq!(extension_for(Some("application/octet-stream"), head), ext);
            assert_eq!(extension_for(None, head), ext);
        }
    }

    #[test]
    fn falls_back_to_content_kind() {
        assert_eq!(extension_for(None, br#"{"a":1}"#), "json");
        assert_eq!(extension_for(None, b"<!doctype html><html>"), "html");
        assert_eq!(extension_for(None, b"<?xml version=\"1.0\"?><r/>"), "xml");
        assert_eq!(extension_for(None, b"hello"), "txt");
        assert_eq!(
            extension_for(Some("application/octet-stream"), b"\x01\x02\0\x03"),
            "bin"
        );
    }

    #[test]
    fn default_name_has_timestamp_and_extension() {
        assert_eq!(
            name(
                Some("application/json"),
                &[],
                Some("https://api.test/users"),
                b"{}"
            ),
            "response-20261206-153012.json"
        );
        assert_eq!(
            name(Some("image/png"), &[], None, b""),
            "response-20261206-153012.png"
        );
    }

    #[test]
    fn content_disposition_filename_wins() {
        let cd = |v: &str| {
            name(
                Some("application/octet-stream"),
                &[("Content-Disposition", v)],
                None,
                b"",
            )
        };
        assert_eq!(cd(r#"attachment; filename="report.xlsx""#), "report.xlsx");
        assert_eq!(cd("attachment; filename=report.xlsx"), "report.xlsx");
        assert_eq!(cd(r#"inline; filename="a \"b\".txt""#), "a _b_.txt");
        // RFC 5987 extended value takes precedence over the plain fallback
        assert_eq!(
            cd(r#"attachment; filename="fallback.xlsx"; filename*=UTF-8''%E6%8A%A5%E8%A1%A8.xlsx"#),
            "报表.xlsx"
        );
        assert_eq!(
            cd("attachment; filename*=iso-8859-1'en'caf%E9.txt"),
            "café.txt"
        );
        // Many backends percent-encode the plain parameter instead of using filename*
        assert_eq!(
            cd(r#"attachment; filename="%E6%8A%A5%E8%A1%A8.xlsx""#),
            "报表.xlsx"
        );
        // Header name is case-insensitive
        assert_eq!(
            name(
                None,
                &[("content-disposition", "attachment; filename=x.csv")],
                None,
                b""
            ),
            "x.csv"
        );
    }

    #[test]
    fn content_disposition_without_extension_gets_one() {
        assert_eq!(
            name(
                Some("application/pdf"),
                &[("Content-Disposition", "attachment; filename=invoice")],
                None,
                b""
            ),
            "invoice.pdf"
        );
    }

    #[test]
    fn server_names_are_sanitized() {
        let cd = |v: &str| name(Some("text/plain"), &[("Content-Disposition", v)], None, b"");
        assert_eq!(
            cd(r#"attachment; filename="../../etc/passwd.txt""#),
            "passwd.txt"
        );
        assert_eq!(cd(r#"attachment; filename="..\\..\\win.ini""#), "win.ini");
        assert_eq!(
            cd(r#"attachment; filename="a<b>:c|d?.txt""#),
            "a_b__c_d_.txt"
        );
        assert_eq!(
            cd(r#"attachment; filename="trailing.txt. ""#),
            "trailing.txt"
        );
        assert_eq!(cd(r#"attachment; filename=".hidden.txt""#), "hidden.txt");
        assert_eq!(cd(r#"attachment; filename="CON.txt""#), "_CON.txt");
        assert_eq!(cd(r#"attachment; filename="lpt1""#), "_lpt1.txt");
        // Nothing usable left: fall back to the timestamped default
        assert_eq!(
            cd(r#"attachment; filename="..""#),
            "response-20261206-153012.txt"
        );
        assert_eq!(cd("attachment"), "response-20261206-153012.txt");
        let long = format!("attachment; filename=\"{}.txt\"", "a".repeat(400));
        let got = cd(&long);
        assert!(got.len() <= 200, "{}", got.len());
        assert!(got.ends_with("a.txt"), "{got}");
    }

    #[test]
    fn url_file_name_used_when_consistent() {
        let url = |ct: Option<&str>, u: &str, head: &[u8]| name(ct, &[], Some(u), head);
        assert_eq!(
            url(
                Some("application/pdf"),
                "https://x.test/files/doc.pdf?sig=1",
                b""
            ),
            "doc.pdf"
        );
        assert_eq!(
            url(Some("image/jpeg"), "https://x.test/a/photo.JPEG", b""),
            "photo.JPEG"
        );
        assert_eq!(
            url(
                Some("application/octet-stream"),
                "https://x.test/dl/archive.tar",
                b"\x01\0"
            ),
            "archive.tar"
        );
        assert_eq!(
            url(Some("text/plain"), "https://x.test/%E6%96%87.md", b""),
            "文.md"
        );
        // An HTML error page served at a .pdf URL is not a PDF
        assert_eq!(
            url(Some("text/html"), "https://x.test/doc.pdf", b""),
            "response-20261206-153012.html"
        );
        // Unknown or missing extensions in the URL are ignored
        assert_eq!(
            url(Some("application/json"), "https://x.test/v1.2/users", b""),
            "response-20261206-153012.json"
        );
        assert_eq!(
            url(Some("application/pdf"), "https://x.test/download.php", b""),
            "response-20261206-153012.pdf"
        );
    }

    #[test]
    fn resolve_appends_missing_extension() {
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str| dir.path().join(n);
        assert_eq!(resolve_save_path(p("data"), "report.xlsx"), p("data.xlsx"));
        assert_eq!(resolve_save_path(p("data."), "report.xlsx"), p("data.xlsx"));
        assert_eq!(
            resolve_save_path(p("data.csv"), "report.xlsx"),
            p("data.csv")
        );
        // Nothing to append when the suggestion itself has no extension
        assert_eq!(resolve_save_path(p("data"), "README"), p("data"));
    }

    #[test]
    fn resolve_never_redirects_onto_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("data.json"), b"keep").unwrap();
        let chosen = dir.path().join("data");
        assert_eq!(resolve_save_path(chosen.clone(), "response.json"), chosen);
        assert!(Path::new(&dir.path().join("data.json")).exists());
    }
}
