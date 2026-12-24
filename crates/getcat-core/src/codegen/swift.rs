//! Swift `URLSession` async/await code generator.

use crate::http::{HttpRequest, OutboundBody, OutboundPart, guess_content_type};

use super::go::escape_mime_param;

/// Encodes a string as a double-quoted Swift string literal.
///
/// Escaping backslashes first ensures any literal `\(` sequence in user data cannot trigger
/// Swift string interpolation.
fn swift_str(value: &str) -> String {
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

pub(super) fn render(req: &HttpRequest, headers: &[(String, String)]) -> String {
    let mut out = String::from("import Foundation\n\n");
    out.push_str(&format!(
        "let url = URL(string: {})!\n\
         var request = URLRequest(url: url)\n\
         request.httpMethod = {}\n",
        swift_str(req.url.as_str()),
        swift_str(req.method.as_str()),
    ));

    for (k, v) in headers {
        out.push_str(&format!(
            "request.addValue({}, forHTTPHeaderField: {})\n",
            swift_str(v),
            swift_str(k)
        ));
    }

    match &req.body {
        OutboundBody::Empty => {}
        OutboundBody::Bytes { data, .. } => {
            let text = String::from_utf8_lossy(data);
            out.push_str(&format!(
                "request.httpBody = {}.data(using: .utf8)\n",
                swift_str(&text)
            ));
        }
        OutboundBody::File { path, .. } => {
            out.push_str(&format!(
                "request.httpBody = try Data(contentsOf: URL(fileURLWithPath: {}))\n",
                swift_str(&path.display().to_string())
            ));
        }
        OutboundBody::Multipart { parts } => {
            out.push_str("\nlet boundary = \"----GetCatBoundary\"\n");
            out.push_str(
                "request.setValue(\"multipart/form-data; boundary=\\(boundary)\", forHTTPHeaderField: \"Content-Type\")\n",
            );
            out.push_str("var body = Data()\n");
            for part in parts {
                match part {
                    OutboundPart::Text { name, value } => {
                        let header = format!(
                            "Content-Disposition: form-data; name=\"{}\"\r\n\r\n{value}\r\n",
                            escape_mime_param(name)
                        );
                        out.push_str("body.append(Data(\"--\\(boundary)\\r\\n\".utf8))\n");
                        out.push_str(&format!("body.append(Data({}.utf8))\n", swift_str(&header)));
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
                        let header = format!(
                            "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n",
                            escape_mime_param(name),
                            escape_mime_param(&file_name)
                        );
                        out.push_str("body.append(Data(\"--\\(boundary)\\r\\n\".utf8))\n");
                        out.push_str(&format!("body.append(Data({}.utf8))\n", swift_str(&header)));
                        out.push_str(&format!(
                            "body.append(try Data(contentsOf: URL(fileURLWithPath: {})))\n",
                            swift_str(&path.display().to_string())
                        ));
                        out.push_str("body.append(Data(\"\\r\\n\".utf8))\n");
                    }
                }
            }
            out.push_str("body.append(Data(\"--\\(boundary)--\\r\\n\".utf8))\n");
            out.push_str("request.httpBody = body\n");
        }
    }

    out.push_str(
        "\nlet (data, _) = try await URLSession.shared.data(for: request)\n\
         print(String(data: data, encoding: .utf8) ?? \"\")\n",
    );

    out
}
