//! Node.js `axios` code generator.

use crate::http::{HttpRequest, OutboundBody, OutboundPart, guess_content_type};

use super::js_fetch::js_str;

pub(super) fn render(req: &HttpRequest, headers: &[(String, String)]) -> String {
    let mut out = String::new();

    let is_multipart = matches!(req.body, OutboundBody::Multipart { .. });
    let needs_fs = match &req.body {
        OutboundBody::File { .. } => true,
        OutboundBody::Multipart { parts } => {
            parts.iter().any(|p| matches!(p, OutboundPart::File { .. }))
        }
        OutboundBody::Empty | OutboundBody::Bytes { .. } => false,
    };

    if needs_fs {
        out.push_str("import fs from \"node:fs\";\n");
    }
    out.push_str("import axios from \"axios\";\n");
    if is_multipart {
        out.push_str("import FormData from \"form-data\";\n");
    }
    out.push('\n');

    let data_prop: Option<String> = match &req.body {
        OutboundBody::Empty => None,
        OutboundBody::Bytes { data, .. } => {
            let text = String::from_utf8_lossy(data);
            Some(format!("data: {}", js_str(&text)))
        }
        OutboundBody::Multipart { parts } => {
            out.push_str("const data = new FormData();\n");
            for part in parts {
                match part {
                    OutboundPart::Text { name, value } => {
                        out.push_str(&format!(
                            "data.append({}, {});\n",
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
                            "data.append({}, fs.createReadStream({}), {{\n  filename: {},\n  contentType: {},\n}});\n",
                            js_str(name),
                            js_str(&path.display().to_string()),
                            js_str(&file_name),
                            js_str(&mime),
                        ));
                    }
                }
            }
            out.push('\n');
            Some("data".to_string())
        }
        OutboundBody::File { path, .. } => Some(format!(
            "data: fs.createReadStream({})",
            js_str(&path.display().to_string())
        )),
    };

    out.push_str("const response = await axios({\n");
    out.push_str(&format!("  method: {},\n", js_str(req.method.as_str())));
    out.push_str(&format!("  url: {},\n", js_str(req.url.as_str())));

    if !headers.is_empty() || is_multipart {
        out.push_str("  headers: {\n");
        for (k, v) in headers {
            out.push_str(&format!("    {}: {},\n", js_str(k), js_str(v)));
        }
        if is_multipart {
            out.push_str("    ...data.getHeaders(),\n");
        }
        out.push_str("  },\n");
    }

    if let Some(prop) = data_prop {
        out.push_str(&format!("  {prop},\n"));
    }

    out.push_str("});\n\n");
    out.push_str("console.log(response.data);\n");
    out
}
