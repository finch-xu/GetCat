//! Go `net/http` standard-library code generator.

use crate::http::{HttpRequest, OutboundBody, OutboundPart, guess_content_type};

/// Encodes a string as a double-quoted Go string literal.
fn go_str(value: &str) -> String {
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
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Escapes quotes, backslashes, and line breaks for MIME `Content-Disposition` parameters.
pub(super) fn escape_mime_param(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str(r"\\"),
            '"' => out.push_str("\\\""),
            '\r' | '\n' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

pub(super) fn render(req: &HttpRequest, headers: &[(String, String)]) -> String {
    let mut imports = vec!["fmt", "io", "net/http"];
    match &req.body {
        OutboundBody::Empty => {}
        OutboundBody::Bytes { .. } => imports.push("strings"),
        OutboundBody::File { .. } => imports.push("os"),
        OutboundBody::Multipart { parts } => {
            imports.push("bytes");
            imports.push("mime/multipart");
            if parts.iter().any(|p| matches!(p, OutboundPart::File { .. })) {
                imports.push("net/textproto");
                imports.push("os");
            }
        }
    }
    imports.sort_unstable();

    let mut out = String::from("package main\n\nimport (\n");
    for pkg in imports {
        out.push_str(&format!("\t\"{pkg}\"\n"));
    }
    out.push_str(")\n\nfunc main() {\n");

    let body_arg = match &req.body {
        OutboundBody::Empty => "nil",
        OutboundBody::Bytes { data, .. } => {
            let text = String::from_utf8_lossy(data);
            out.push_str(&format!(
                "\tpayload := strings.NewReader({})\n\n",
                go_str(&text)
            ));
            "payload"
        }
        OutboundBody::File { path, .. } => {
            out.push_str(&format!(
                "\tfile, err := os.Open({})\n\
                 \tif err != nil {{\n\
                 \t\tpanic(err)\n\
                 \t}}\n\
                 \tdefer file.Close()\n\n",
                go_str(&path.display().to_string())
            ));
            "file"
        }
        OutboundBody::Multipart { parts } => {
            out.push_str("\tvar body bytes.Buffer\n\twriter := multipart.NewWriter(&body)\n");
            for part in parts {
                match part {
                    OutboundPart::Text { name, value } => {
                        out.push_str(&format!(
                            "\tif err := writer.WriteField({}, {}); err != nil {{\n\
                             \t\tpanic(err)\n\
                             \t}}\n",
                            go_str(name),
                            go_str(value)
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
                        let disposition = format!(
                            "form-data; name=\"{}\"; filename=\"{}\"",
                            escape_mime_param(name),
                            escape_mime_param(&file_name)
                        );
                        out.push_str(&format!(
                            "\t{{\n\
                             \t\tfile, err := os.Open({})\n\
                             \t\tif err != nil {{\n\
                             \t\t\tpanic(err)\n\
                             \t\t}}\n\
                             \t\tdefer file.Close()\n\
                             \t\th := make(textproto.MIMEHeader)\n\
                             \t\th.Set(\"Content-Disposition\", {})\n\
                             \t\th.Set(\"Content-Type\", {})\n\
                             \t\tpart, err := writer.CreatePart(h)\n\
                             \t\tif err != nil {{\n\
                             \t\t\tpanic(err)\n\
                             \t\t}}\n\
                             \t\tif _, err := io.Copy(part, file); err != nil {{\n\
                             \t\t\tpanic(err)\n\
                             \t\t}}\n\
                             \t}}\n",
                            go_str(&path.display().to_string()),
                            go_str(&disposition),
                            go_str(&mime),
                        ));
                    }
                }
            }
            out.push_str(
                "\tif err := writer.Close(); err != nil {\n\
                 \t\tpanic(err)\n\
                 \t}\n\n",
            );
            "&body"
        }
    };

    out.push_str(&format!(
        "\treq, err := http.NewRequest({}, {}, {body_arg})\n\
         \tif err != nil {{\n\
         \t\tpanic(err)\n\
         \t}}\n",
        go_str(req.method.as_str()),
        go_str(req.url.as_str()),
    ));

    if matches!(req.body, OutboundBody::Multipart { .. }) {
        out.push_str("\treq.Header.Set(\"Content-Type\", writer.FormDataContentType())\n");
    }
    for (k, v) in headers {
        out.push_str(&format!("\treq.Header.Add({}, {})\n", go_str(k), go_str(v)));
    }

    out.push_str(
        "\n\tclient := &http.Client{}\n\
         \tresp, err := client.Do(req)\n\
         \tif err != nil {\n\
         \t\tpanic(err)\n\
         \t}\n\
         \tdefer resp.Body.Close()\n\n\
         \trespBody, err := io.ReadAll(resp.Body)\n\
         \tif err != nil {\n\
         \t\tpanic(err)\n\
         \t}\n\
         \tfmt.Println(string(respBody))\n\
         }\n",
    );

    out
}
