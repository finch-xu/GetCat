//! HTTPie (`http`) CLI code generator.

use crate::http::{HttpRequest, OutboundBody, OutboundPart, guess_content_type};

use super::curl::quote_posix;

/// Formats a single HTTPie header item.
///
/// HTTPie interprets `Header:` (with nothing after the colon) as *unsetting* the header;
/// `Header:;` is the syntax for sending an explicit empty header value.
fn header_item(key: &str, value: &str) -> String {
    if value.is_empty() {
        format!("{key}:;")
    } else {
        format!("{key}: {value}")
    }
}

/// Escapes HTTPie request-item separator characters inside a form field name.
fn escape_field_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '\\' | '=' | ':' | '@') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn form_item(part: &OutboundPart) -> String {
    match part {
        OutboundPart::Text { name, value } => {
            format!("{}={value}", escape_field_name(name))
        }
        OutboundPart::File {
            name,
            path,
            content_type,
        } => {
            let mime = content_type
                .clone()
                .unwrap_or_else(|| guess_content_type(path).to_string());
            format!("{}@{};type={mime}", escape_field_name(name), path.display())
        }
    }
}

pub(super) fn render(req: &HttpRequest, headers: &[(String, String)]) -> String {
    let mut parts = Vec::new();
    let mut first = String::from("http");

    match &req.body {
        OutboundBody::Multipart { .. } => first.push_str(" --multipart"),
        OutboundBody::Bytes { data, .. } => {
            let text = String::from_utf8_lossy(data);
            first.push_str(&format!(" --raw {}", quote_posix(&text)));
        }
        OutboundBody::Empty | OutboundBody::File { .. } => {}
    }

    first.push_str(&format!(
        " {} {}",
        req.method.as_str(),
        quote_posix(req.url.as_str())
    ));
    parts.push(first);

    for (key, value) in headers {
        parts.push(quote_posix(&header_item(key, value)));
    }

    match &req.body {
        OutboundBody::Multipart { parts: fields } => {
            for field in fields {
                parts.push(quote_posix(&form_item(field)));
            }
        }
        OutboundBody::File { path, .. } => {
            parts.push(format!("< {}", quote_posix(&path.display().to_string())));
        }
        OutboundBody::Empty | OutboundBody::Bytes { .. } => {}
    }

    parts.join(" \\\n  ")
}
