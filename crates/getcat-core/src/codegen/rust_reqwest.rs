//! Rust `reqwest` async code generator.

use crate::http::{HttpRequest, OutboundBody, OutboundPart, guess_content_type};

/// Encodes a string as a double-quoted Rust string literal.
fn rust_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{{{:02x}}}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn method_expr(method: &str) -> String {
    match method {
        "GET" => "Method::GET".to_string(),
        "POST" => "Method::POST".to_string(),
        "PUT" => "Method::PUT".to_string(),
        "PATCH" => "Method::PATCH".to_string(),
        "DELETE" => "Method::DELETE".to_string(),
        "HEAD" => "Method::HEAD".to_string(),
        "OPTIONS" => "Method::OPTIONS".to_string(),
        other => format!("Method::from_bytes({}.as_bytes())?", rust_str(other)),
    }
}

pub(super) fn render(req: &HttpRequest, headers: &[(String, String)]) -> String {
    let mut out = String::from(
        "use reqwest::Method;\n\n\
         #[tokio::main]\n\
         async fn main() -> Result<(), Box<dyn std::error::Error>> {\n\
         \x20   let client = reqwest::Client::new();\n\n",
    );

    let body_chain: Option<String> = match &req.body {
        OutboundBody::Empty => None,
        OutboundBody::Bytes { data, .. } => {
            let text = String::from_utf8_lossy(data);
            Some(format!("        .body({})\n", rust_str(&text)))
        }
        OutboundBody::File { path, .. } => {
            out.push_str(&format!(
                "    let body = tokio::fs::read({}).await?;\n\n",
                rust_str(&path.display().to_string())
            ));
            Some("        .body(body)\n".to_string())
        }
        OutboundBody::Multipart { parts } => {
            out.push_str("    let form = reqwest::multipart::Form::new()\n");
            for part in parts {
                match part {
                    OutboundPart::Text { name, value } => {
                        out.push_str(&format!(
                            "        .text({}, {})\n",
                            rust_str(name),
                            rust_str(value)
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
                            "        .part(\n\
                             \x20           {},\n\
                             \x20           reqwest::multipart::Part::bytes(tokio::fs::read({}).await?)\n\
                             \x20               .file_name({})\n\
                             \x20               .mime_str({})?,\n\
                             \x20       )\n",
                            rust_str(name),
                            rust_str(&path.display().to_string()),
                            rust_str(&file_name),
                            rust_str(&mime),
                        ));
                    }
                }
            }
            // Terminate the `let form = ...` expression cleanly with a semicolon.
            out.pop();
            out.push_str(";\n\n");
            Some("        .multipart(form)\n".to_string())
        }
    };

    out.push_str(&format!(
        "    let response = client\n\
         \x20       .request({}, {})\n",
        method_expr(req.method.as_str()),
        rust_str(req.url.as_str()),
    ));

    for (k, v) in headers {
        out.push_str(&format!(
            "        .header({}, {})\n",
            rust_str(k),
            rust_str(v)
        ));
    }

    if let Some(chain) = body_chain {
        out.push_str(&chain);
    }

    out.push_str(
        "        .send()\n\
         \x20       .await?;\n\n\
         \x20   println!(\"{}\", response.text().await?);\n\
         \x20   Ok(())\n\
         }\n",
    );

    out
}
