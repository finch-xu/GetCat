//! Java 11+ `java.net.http.HttpClient` code generator.

use crate::http::{HttpRequest, OutboundBody, OutboundPart, guess_content_type};

use super::go::escape_mime_param;

/// Encodes a string as a double-quoted Java string literal.
fn java_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str(r"\n"),
            '\r' => out.push_str(r"\r"),
            '\t' => out.push_str(r"\t"),
            '\x08' => out.push_str(r"\b"),
            '\x0c' => out.push_str(r"\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(super) fn render(req: &HttpRequest, headers: &[(String, String)]) -> String {
    let mut imports = vec![
        "java.net.URI",
        "java.net.http.HttpClient",
        "java.net.http.HttpRequest",
        "java.net.http.HttpResponse",
    ];
    match &req.body {
        OutboundBody::Empty | OutboundBody::Bytes { .. } => {}
        OutboundBody::File { .. } => {
            imports.push("java.nio.file.Path");
        }
        OutboundBody::Multipart { parts } => {
            imports.push("java.io.ByteArrayOutputStream");
            imports.push("java.nio.charset.StandardCharsets");
            if parts.iter().any(|p| matches!(p, OutboundPart::File { .. })) {
                imports.push("java.nio.file.Files");
                imports.push("java.nio.file.Path");
            }
        }
    }
    imports.sort_unstable();

    let mut out = String::new();
    for imp in imports {
        out.push_str(&format!("import {imp};\n"));
    }
    out.push_str(
        "\npublic class Main {\n    public static void main(String[] args) throws Exception {\n",
    );

    let publisher_expr = match &req.body {
        OutboundBody::Empty => "HttpRequest.BodyPublishers.noBody()".to_string(),
        OutboundBody::Bytes { data, .. } => {
            let text = String::from_utf8_lossy(data);
            format!("HttpRequest.BodyPublishers.ofString({})", java_str(&text))
        }
        OutboundBody::File { path, .. } => {
            format!(
                "HttpRequest.BodyPublishers.ofFile(Path.of({}))",
                java_str(&path.display().to_string())
            )
        }
        OutboundBody::Multipart { parts } => {
            out.push_str("        String boundary = \"----GetCatBoundary\";\n");
            out.push_str("        ByteArrayOutputStream body = new ByteArrayOutputStream();\n");
            for part in parts {
                match part {
                    OutboundPart::Text { name, value } => {
                        let chunk = format!(
                            "\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n{value}\r\n",
                            escape_mime_param(name)
                        );
                        out.push_str(&format!(
                            "        body.write((\"--\" + boundary + {}).getBytes(StandardCharsets.UTF_8));\n",
                            java_str(&chunk)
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
                        let header_chunk = format!(
                            "\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {mime}\r\n\r\n",
                            escape_mime_param(name),
                            escape_mime_param(&file_name)
                        );
                        out.push_str(&format!(
                            "        body.write((\"--\" + boundary + {}).getBytes(StandardCharsets.UTF_8));\n\
                             \x20       body.write(Files.readAllBytes(Path.of({})));\n\
                             \x20       body.write(\"\\r\\n\".getBytes(StandardCharsets.UTF_8));\n",
                            java_str(&header_chunk),
                            java_str(&path.display().to_string()),
                        ));
                    }
                }
            }
            out.push_str(
                "        body.write((\"--\" + boundary + \"--\\r\\n\").getBytes(StandardCharsets.UTF_8));\n\n",
            );
            "HttpRequest.BodyPublishers.ofByteArray(body.toByteArray())".to_string()
        }
    };

    out.push_str("        HttpClient client = HttpClient.newHttpClient();\n");
    out.push_str("        HttpRequest request = HttpRequest.newBuilder()\n");
    out.push_str(&format!(
        "            .uri(URI.create({}))\n",
        java_str(req.url.as_str())
    ));

    if matches!(req.body, OutboundBody::Multipart { .. }) {
        out.push_str(
            "            .header(\"Content-Type\", \"multipart/form-data; boundary=\" + boundary)\n",
        );
    }
    for (k, v) in headers {
        out.push_str(&format!(
            "            .header({}, {})\n",
            java_str(k),
            java_str(v)
        ));
    }

    out.push_str(&format!(
        "            .method({}, {publisher_expr})\n\
         \x20           .build();\n\n\
         \x20       HttpResponse<String> response = client.send(request, HttpResponse.BodyHandlers.ofString());\n\
         \x20       System.out.println(response.body());\n\
         \x20   }}\n\
         }}\n",
        java_str(req.method.as_str()),
    ));

    out
}
