//! JavaScript `fetch` code generator (standard Fetch API, Node.js 20+ compatible for file uploads).

use crate::http::{HttpRequest, OutboundBody, OutboundPart, guess_content_type};

/// Encodes a string as a double-quoted JavaScript string literal.
pub(super) fn js_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            '\u{2028}' => out.push_str(r"\u2028"),
            '\u{2029}' => out.push_str(r"\u2029"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn headers_block(headers: &[(String, String)], indent: &str) -> String {
    if headers.is_empty() {
        return "{}".to_string();
    }
    let entry_indent = format!("{indent}  ");
    let rows: Vec<String> = headers
        .iter()
        .map(|(k, v)| format!("{entry_indent}{}: {},", js_str(k), js_str(v)))
        .collect();
    format!("{{\n{}\n{indent}}}", rows.join("\n"))
}

pub(super) fn render(req: &HttpRequest, headers: &[(String, String)]) -> String {
    let mut out = String::new();

    let needs_fs = match &req.body {
        OutboundBody::File { .. } => true,
        OutboundBody::Multipart { parts } => {
            parts.iter().any(|p| matches!(p, OutboundPart::File { .. }))
        }
        OutboundBody::Empty | OutboundBody::Bytes { .. } => false,
    };

    if needs_fs {
        out.push_str("import { openAsBlob } from \"node:fs\";\n\n");
    }

    let body_prop: Option<String> = match &req.body {
        OutboundBody::Empty => None,
        OutboundBody::Bytes { data, .. } => {
            let text = String::from_utf8_lossy(data);
            Some(format!("body: {}", js_str(&text)))
        }
        OutboundBody::Multipart { parts } => {
            out.push_str("const formData = new FormData();\n");
            for part in parts {
                match part {
                    OutboundPart::Text { name, value } => {
                        out.push_str(&format!(
                            "formData.append({}, {});\n",
                            js_str(name),
                            js_str(value)
                        ));
                    }
                    OutboundPart::File {
                        name,
                        path,
                        content_type,
                    } => {
                        let file_name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "file".to_string());
                        let mime = content_type
                            .clone()
                            .unwrap_or_else(|| guess_content_type(path).to_string());
                        out.push_str(&format!(
                            "formData.append({}, await openAsBlob({}, {{ type: {} }}), {});\n",
                            js_str(name),
                            js_str(&path.display().to_string()),
                            js_str(&mime),
                            js_str(&file_name),
                        ));
                    }
                }
            }
            out.push('\n');
            Some("body: formData".to_string())
        }
        OutboundBody::File { path, content_type } => {
            let blob_call = match content_type {
                Some(mime) => format!(
                    "await openAsBlob({}, {{ type: {} }})",
                    js_str(&path.display().to_string()),
                    js_str(mime)
                ),
                None => format!("await openAsBlob({})", js_str(&path.display().to_string())),
            };
            out.push_str(&format!("const body = {blob_call};\n\n"));
            Some("body".to_string())
        }
    };

    out.push_str(&format!(
        "const response = await fetch({}, {{\n",
        js_str(req.url.as_str())
    ));
    out.push_str(&format!("  method: {},\n", js_str(req.method.as_str())));
    if !headers.is_empty() {
        out.push_str(&format!("  headers: {},\n", headers_block(headers, "  ")));
    }
    if let Some(prop) = body_prop {
        out.push_str(&format!("  {prop},\n"));
    }
    out.push_str("});\n\n");
    out.push_str("const data = await response.text();\n");
    out.push_str("console.log(data);\n");
    out
}
