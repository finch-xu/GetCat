//! Lightweight, zero-dependency XML extraction and formatting helpers shared by
//! `sync/{s3, webdav}` and `storage/{s3, webdav}`.

use percent_encoding::percent_decode_str;
use url::Url;

use crate::storage::{StorageEntry, StorageListResult};

/// Strips optional surrounding double quotes and weak `W/` prefix from an HTTP ETag header.
pub(crate) fn normalize_etag(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_weak = trimmed.strip_prefix("W/").unwrap_or(trimmed);
    without_weak.trim_matches('"').to_string()
}

/// Extracts inner slices for every `<tag>...</tag>` or `<ns:tag ...>...</ns:tag>` element.
pub(crate) fn extract_xml_blocks<'a>(xml: &'a str, tag: &str) -> Vec<&'a str> {
    let mut blocks = Vec::new();
    let mut rest = xml;
    let open_plain = format!("<{tag}>");
    let open_attr = format!("<{tag} ");
    let open_ns = format!(":{tag}>");
    let open_ns_attr = format!(":{tag} ");
    let close_plain = format!("</{tag}>");
    let close_ns = format!(":{tag}>");

    while !rest.is_empty() {
        let start = find_open_tag(rest, &open_plain, &open_ns, &open_attr, &open_ns_attr);
        let Some((content_start, after_open)) = start else {
            break;
        };
        let after = &rest[after_open..];
        let end = find_close_tag(after, &close_plain, &close_ns);
        let Some((content_end, next_offset)) = end else {
            break;
        };
        blocks.push(&rest[content_start..after_open + content_end]);
        rest = &after[next_offset..];
    }
    blocks
}

fn find_open_tag(
    xml: &str,
    open_plain: &str,
    open_ns: &str,
    open_attr: &str,
    open_ns_attr: &str,
) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    let mut consider = |pos: usize, end: usize| {
        if best.is_none_or(|(b, _)| pos < b) {
            best = Some((pos, end));
        }
    };

    if let Some(pos) = xml.find(open_plain) {
        consider(pos, pos + open_plain.len());
    }
    if let Some(pos) = xml.find(open_attr)
        && let Some(gt) = xml[pos..].find('>')
        && !xml[pos..pos + gt].ends_with('/')
    {
        consider(pos, pos + gt + 1);
    }
    for needle in [open_ns, open_ns_attr] {
        let mut search_from = 0;
        while let Some(rel) = xml[search_from..].find(needle) {
            let idx = search_from + rel;
            if let Some(lt) = xml[..idx].rfind('<')
                && !xml[lt..idx].starts_with("</")
                && !xml[lt..idx].contains('>')
            {
                if needle.ends_with('>') {
                    consider(lt, idx + needle.len());
                    break;
                }
                if let Some(gt) = xml[idx..].find('>')
                    && !xml[idx..idx + gt].ends_with('/')
                {
                    consider(lt, idx + gt + 1);
                    break;
                }
            }
            search_from = idx + needle.len();
        }
    }
    best.map(|(_, end)| (end, end))
}

fn find_close_tag(xml: &str, close_plain: &str, close_ns: &str) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    if let Some(pos) = xml.find(close_plain) {
        best = Some((pos, pos + close_plain.len()));
    }
    let mut search_from = 0;
    while let Some(rel) = xml[search_from..].find(close_ns) {
        let idx = search_from + rel;
        if let Some(lt) = xml[..idx].rfind("</")
            && !xml[lt..idx].contains('>')
        {
            let end = idx + close_ns.len();
            if best.is_none_or(|(b, _)| lt < b) {
                best = Some((lt, end));
            }
            break;
        }
        search_from = idx + close_ns.len();
    }
    best
}

/// Returns the text inside the first matching XML tag, with basic entities decoded.
pub(crate) fn extract_xml_text(xml: &str, tag: &str) -> Option<String> {
    extract_xml_blocks(xml, tag)
        .into_iter()
        .next()
        .map(unescape_xml)
}

pub(crate) fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&#34;", "\"")
        .replace("&amp;", "&")
}

/// Escapes special XML characters for outgoing request bodies.
pub fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Parses an S3 `ListBuckets` response into directory-style [`StorageEntry`] items.
pub fn parse_s3_list_buckets(xml: &str) -> Vec<StorageEntry> {
    extract_xml_blocks(xml, "Bucket")
        .into_iter()
        .filter_map(|block| {
            let name = extract_xml_text(block, "Name")?.trim().to_string();
            if name.is_empty() {
                return None;
            }
            let last_modified = extract_xml_text(block, "CreationDate").unwrap_or_default();
            Some(StorageEntry {
                name: name.clone(),
                path: name,
                is_dir: true,
                size: 0,
                etag: String::new(),
                last_modified,
                content_type: "bucket".into(),
            })
        })
        .collect()
}

/// Parses an S3 `ListObjectsV2` response, honoring `CommonPrefixes` as folders.
pub fn parse_s3_list_objects_v2(xml: &str, prefix: &str) -> StorageListResult {
    let norm_prefix = prefix.trim_start_matches('/');
    let mut entries = Vec::new();

    for block in extract_xml_blocks(xml, "CommonPrefixes") {
        let Some(raw) = extract_xml_text(block, "Prefix") else {
            continue;
        };
        let path = raw.trim().to_string();
        let name = path
            .strip_prefix(norm_prefix)
            .unwrap_or(&path)
            .trim_start_matches('/')
            .to_string();
        if name.is_empty() {
            continue;
        }
        entries.push(StorageEntry {
            name,
            path,
            is_dir: true,
            size: 0,
            etag: String::new(),
            last_modified: String::new(),
            content_type: "directory".into(),
        });
    }

    for block in extract_xml_blocks(xml, "Contents") {
        let Some(key) = extract_xml_text(block, "Key") else {
            continue;
        };
        let rel = key
            .strip_prefix(norm_prefix)
            .unwrap_or(&key)
            .trim_start_matches('/')
            .to_string();
        // Skip the directory marker object representing the current prefix itself.
        if rel.is_empty() {
            continue;
        }
        let is_dir = key.ends_with('/');
        let etag = extract_xml_text(block, "ETag")
            .map(|e| normalize_etag(&e))
            .unwrap_or_default();
        let size = extract_xml_text(block, "Size")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let last_modified = extract_xml_text(block, "LastModified").unwrap_or_default();
        entries.push(StorageEntry {
            name: rel,
            path: key,
            is_dir,
            size,
            etag,
            last_modified,
            content_type: if is_dir {
                "directory".into()
            } else {
                String::new()
            },
        });
    }

    let truncated =
        extract_xml_text(xml, "IsTruncated").is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    let next_token = if truncated {
        extract_xml_text(xml, "NextContinuationToken")
    } else {
        None
    };

    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    StorageListResult {
        entries,
        truncated,
        next_token,
    }
}

/// Extracts `(Code, Message)` from an S3 XML `<Error>` response when present.
pub fn parse_s3_error(xml: &str) -> Option<(String, String)> {
    let code = extract_xml_text(xml, "Code")?;
    let message = extract_xml_text(xml, "Message").unwrap_or_default();
    Some((code, message))
}

/// Extracts `<UploadId>` from a `CreateMultipartUpload` response.
pub fn parse_s3_initiate_multipart(xml: &str) -> Option<String> {
    extract_xml_text(xml, "UploadId")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Builds the `<CompleteMultipartUpload>` XML body for `(part_number, etag)` pairs.
pub fn build_s3_complete_multipart_xml(parts: &[(u32, String)]) -> String {
    let mut out = String::from("<CompleteMultipartUpload>");
    for (num, etag) in parts {
        let clean = normalize_etag(etag);
        out.push_str(&format!(
            "<Part><PartNumber>{num}</PartNumber><ETag>\"{}\"</ETag></Part>",
            escape_xml(&clean)
        ));
    }
    out.push_str("</CompleteMultipartUpload>");
    out
}

/// Parses a WebDAV `207 Multi-Status` XML body into [`StorageEntry`] items,
/// omitting the container entry corresponding to `current_url_path`.
pub fn parse_webdav_multistatus(
    xml: &str,
    base_url_path: &str,
    current_rel_path: &str,
) -> Vec<StorageEntry> {
    let base_norm = base_url_path.trim_end_matches('/');
    let cur_norm = current_rel_path.trim().trim_matches('/');
    let mut entries = Vec::new();

    for block in extract_xml_blocks(xml, "response") {
        let Some(href) = extract_xml_text(block, "href") else {
            continue;
        };
        let href_path = Url::parse(&href)
            .map(|u| u.path().to_string())
            .unwrap_or(href);
        let decoded = percent_decode_str(&href_path)
            .decode_utf8_lossy()
            .into_owned();
        let rel = decoded
            .strip_prefix(base_norm)
            .unwrap_or(&decoded)
            .trim_matches('/')
            .to_string();

        // Skip the entry for the directory itself.
        if rel == cur_norm || (rel.is_empty() && cur_norm.is_empty()) {
            continue;
        }
        let is_dir = block.contains("resourcetype")
            && extract_xml_blocks(block, "resourcetype")
                .first()
                .is_some_and(|rt| rt.contains("collection"))
            || href_path.ends_with('/');

        let name = if cur_norm.is_empty() {
            rel.clone()
        } else {
            rel.strip_prefix(&format!("{cur_norm}/"))
                .unwrap_or(&rel)
                .to_string()
        };
        let display_name = if is_dir {
            format!("{}/", name.trim_end_matches('/'))
        } else {
            name
        };
        let path = if is_dir {
            format!("{}/", rel.trim_end_matches('/'))
        } else {
            rel
        };
        if display_name.is_empty() || display_name == "/" {
            continue;
        }

        let etag = extract_xml_text(block, "getetag")
            .map(|e| normalize_etag(&e))
            .unwrap_or_default();
        let size = extract_xml_text(block, "getcontentlength")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let last_modified = extract_xml_text(block, "getlastmodified").unwrap_or_default();
        let content_type = if is_dir {
            "directory".into()
        } else {
            extract_xml_text(block, "getcontenttype").unwrap_or_default()
        };

        entries.push(StorageEntry {
            name: display_name,
            path,
            is_dir,
            size,
            etag,
            last_modified,
            content_type,
        });
    }

    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_s3_list_objects_v2_with_common_prefixes_and_pagination() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
  <IsTruncated>true</IsTruncated>
  <NextContinuationToken>tok-2</NextContinuationToken>
  <CommonPrefixes><Prefix>uploads/images/</Prefix></CommonPrefixes>
  <Contents>
    <Key>uploads/</Key>
    <Size>0</Size>
  </Contents>
  <Contents>
    <Key>uploads/a&amp;b.json</Key>
    <LastModified>2026-12-20T01:02:03.000Z</LastModified>
    <ETag>&quot;abc123&quot;</ETag>
    <Size>42</Size>
  </Contents>
</ListBucketResult>"#;

        let res = parse_s3_list_objects_v2(xml, "uploads/");
        assert!(res.truncated);
        assert_eq!(res.next_token.as_deref(), Some("tok-2"));
        assert_eq!(res.entries.len(), 2);
        assert!(res.entries[0].is_dir);
        assert_eq!(res.entries[0].name, "images/");
        assert_eq!(res.entries[0].path, "uploads/images/");
        assert!(!res.entries[1].is_dir);
        assert_eq!(res.entries[1].name, "a&b.json");
        assert_eq!(res.entries[1].etag, "abc123");
        assert_eq!(res.entries[1].size, 42);
    }

    #[test]
    fn parses_s3_buckets_error_and_multipart() {
        let buckets = parse_s3_list_buckets(
            r#"<ListAllMyBucketsResult><Buckets><Bucket><Name>alpha</Name><CreationDate>2026-01-01</CreationDate></Bucket></Buckets></ListAllMyBucketsResult>"#,
        );
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].name, "alpha");
        assert!(buckets[0].is_dir);

        let err = parse_s3_error(
            r#"<Error><Code>NotImplemented</Code><Message>ACL unsupported</Message></Error>"#,
        );
        assert_eq!(
            err,
            Some(("NotImplemented".into(), "ACL unsupported".into()))
        );

        let upload_id = parse_s3_initiate_multipart(
            r#"<InitiateMultipartUploadResult><UploadId>up-123</UploadId></InitiateMultipartUploadResult>"#,
        );
        assert_eq!(upload_id.as_deref(), Some("up-123"));

        let xml =
            build_s3_complete_multipart_xml(&[(1, "etag-1".into()), (2, "\"etag-2\"".into())]);
        assert_eq!(
            xml,
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>\"etag-1\"</ETag></Part><Part><PartNumber>2</PartNumber><ETag>\"etag-2\"</ETag></Part></CompleteMultipartUpload>"
        );
    }

    #[test]
    fn parses_webdav_multistatus_with_namespaced_attributes() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response xmlns:s="http://example.com">
    <d:href>/remote.php/dav/files/alice/team/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/remote.php/dav/files/alice/team/docs/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/remote.php/dav/files/alice/team/hello%20world.txt</d:href>
    <d:propstat>
      <d:prop>
        <d:getetag>"dav-etag-9"</d:getetag>
        <d:getcontentlength>128</d:getcontentlength>
        <d:getcontenttype>text/plain</d:getcontenttype>
        <d:getlastmodified>Sun, 20 Dec 2026 04:00:00 GMT</d:getlastmodified>
        <d:resourcetype/>
      </d:prop>
    </d:propstat>
  </d:response>
</d:multistatus>"#;

        let entries = parse_webdav_multistatus(xml, "/remote.php/dav/files/alice/team", "");
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_dir);
        assert_eq!(entries[0].name, "docs/");
        assert!(!entries[1].is_dir);
        assert_eq!(entries[1].name, "hello world.txt");
        assert_eq!(entries[1].etag, "dav-etag-9");
        assert_eq!(entries[1].size, 128);
        assert_eq!(entries[1].content_type, "text/plain");
    }
}
