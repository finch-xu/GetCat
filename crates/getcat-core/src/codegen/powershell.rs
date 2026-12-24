//! PowerShell `Invoke-RestMethod` code generator.

use crate::http::{HttpRequest, OutboundBody, OutboundPart};

/// Encodes a string as a PowerShell literal.
///
/// Uses verbatim single-quoted strings (`'...'` with `''` escaping) whenever there are no
/// newlines or control characters so `$` and backticks stay untouched; falls back to a
/// backtick-escaped double-quoted string when newlines or control characters are present.
fn ps_str(value: &str) -> String {
    let has_control = value.chars().any(|c| (c as u32) < 0x20);
    if !has_control {
        return format!("'{}'", value.replace('\'', "''"));
    }

    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '`' => out.push_str("``"),
            '"' => out.push_str("`\""),
            '$' => out.push_str("`$"),
            '\n' => out.push_str("`n"),
            '\r' => out.push_str("`r"),
            '\t' => out.push_str("`t"),
            '\0' => out.push_str("`0"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("$([char]{})", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(super) fn render(req: &HttpRequest, headers: &[(String, String)]) -> String {
    let mut out = String::new();

    if !headers.is_empty() {
        // PowerShell hash literals forbid case-insensitive duplicate keys; combine repeated
        // headers using RFC 9110 rules ("; " for Cookie, ", " otherwise).
        let mut merged: Vec<(&str, String)> = Vec::new();
        for (k, v) in headers {
            if let Some((_, existing)) =
                merged.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(k))
            {
                let sep = if k.eq_ignore_ascii_case("cookie") {
                    "; "
                } else {
                    ", "
                };
                existing.push_str(sep);
                existing.push_str(v);
            } else {
                merged.push((k.as_str(), v.clone()));
            }
        }
        out.push_str("$headers = @{\n");
        for (k, v) in merged {
            out.push_str(&format!("    {} = {}\n", ps_str(k), ps_str(&v)));
        }
        out.push_str("}\n\n");
    }

    let body_flag = match &req.body {
        OutboundBody::Empty => String::new(),
        OutboundBody::Bytes { data, .. } => {
            let text = String::from_utf8_lossy(data);
            out.push_str(&format!("$body = {}\n\n", ps_str(&text)));
            " -Body $body".to_string()
        }
        OutboundBody::Multipart { parts } => {
            // Group values by key so duplicate field names remain valid in a PowerShell hashtable.
            let mut grouped: Vec<(&str, Vec<String>)> = Vec::new();
            for part in parts {
                let (name, expr) = match part {
                    OutboundPart::Text { name, value } => (name.as_str(), ps_str(value)),
                    OutboundPart::File { name, path, .. } => (
                        name.as_str(),
                        format!("Get-Item -Path {}", ps_str(&path.display().to_string())),
                    ),
                };
                if let Some((_, values)) = grouped.iter_mut().find(|(k, _)| *k == name) {
                    values.push(expr);
                } else {
                    grouped.push((name, vec![expr]));
                }
            }
            out.push_str("$form = @{\n");
            for (name, values) in grouped {
                let rhs = if values.len() == 1 {
                    values.into_iter().next().unwrap_or_default()
                } else {
                    format!("@({})", values.join(", "))
                };
                out.push_str(&format!("    {} = {rhs}\n", ps_str(name)));
            }
            out.push_str("}\n\n");
            " -Form $form".to_string()
        }
        OutboundBody::File { path, .. } => {
            format!(" -InFile {}", ps_str(&path.display().to_string()))
        }
    };

    let headers_flag = if headers.is_empty() {
        ""
    } else {
        " -Headers $headers"
    };

    out.push_str(&format!(
        "$response = Invoke-RestMethod -Uri {} -Method {}{headers_flag}{body_flag}\n\
         $response\n",
        ps_str(req.url.as_str()),
        ps_str(req.method.as_str()),
    ));

    out
}
