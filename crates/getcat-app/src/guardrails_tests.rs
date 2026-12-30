//! Structural and catalog guardrails for `getcat-app`.
//!
//! These checks scan `crates/getcat-app/src/` directly so newly added views, buttons, icons,
//! placeholders, translation calls, and themes are verified automatically without maintaining
//! manual allowlists.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use getcat_core::model::ColorScheme;
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::{AssetSource as _, TestAppContext};

use crate::assets::AppAssets;
use crate::theme;

fn app_src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn non_test_portion(src: &str) -> &str {
    // Split before `#[cfg(test)]` test modules at the end of files.
    let bytes = src.as_bytes();
    let needle = b"#[cfg(test)]";
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let after = src[i + needle.len()..].trim_start();
            if after.starts_with("mod ") {
                return &src[..i];
            }
        }
        i += 1;
    }
    src
}

/// Strips `//` and `/* ... */` comments while preserving string literals and line count.
fn strip_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        // Raw string literals r#"..."#
        if b == b'r' && i + 1 < bytes.len() && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#') {
            let mut j = i + 1;
            let mut hashes = 0usize;
            while j < bytes.len() && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'"' {
                j += 1;
                while j < bytes.len() {
                    if bytes[j] == b'"' {
                        let mut k = j + 1;
                        let mut matched = 0usize;
                        while matched < hashes && k < bytes.len() && bytes[k] == b'#' {
                            matched += 1;
                            k += 1;
                        }
                        if matched == hashes {
                            j = k;
                            break;
                        }
                    }
                    j += 1;
                }
                out.push_str(&src[i..j]);
                i = j;
                continue;
            }
        }
        // Regular string literal
        if b == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&src[start..i]);
            continue;
        }
        // Line comment
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (nested)
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn line_number_at(src: &str, byte_idx: usize) -> usize {
    src[..byte_idx].bytes().filter(|&b| b == b'\n').count() + 1
}

fn flatten_en_yaml(value: &serde_json::Value, prefix: &str, out: &mut BTreeMap<String, String>) {
    let map = value
        .as_object()
        .unwrap_or_else(|| panic!("expected YAML mapping at `{prefix}`"));
    for (k, v) in map {
        if prefix.is_empty() && k == "_version" {
            continue;
        }
        let full = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        if v.is_object() {
            flatten_en_yaml(v, &full, out);
        } else {
            let text = v
                .as_str()
                .unwrap_or_else(|| panic!("expected string for `{full}`"));
            out.insert(full, text.to_string());
        }
    }
}

fn extract_placeholders(text: &str) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    let mut rest = text;
    while let Some(start) = rest.find("%{") {
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            set.insert(after[..end].to_string());
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    set
}

fn find_matching_delim(s: &str, open_idx: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == b'"' {
                    break;
                }
                i += 1;
            }
        } else if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_commas(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let bytes = inner.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            cur.push_str(&inner[start..i]);
            continue;
        }
        if matches!(b, b'(' | b'[' | b'{') {
            depth += 1;
        } else if matches!(b, b')' | b']' | b'}') {
            depth -= 1;
        } else if b == b',' && depth == 0 {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
            cur.clear();
            i += 1;
            continue;
        }
        let ch = inner[i..].chars().next().unwrap();
        cur.push(ch);
        i += ch.len_utf8();
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed.to_string());
    }
    parts
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[test]
fn every_tr_and_t_call_key_and_placeholder_matches_en_yml() {
    let en_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("locales/en.yml");
    let en_raw = fs::read_to_string(&en_path).unwrap();
    let en_doc: serde_json::Value = serde_saphyr::from_str(&en_raw).unwrap();
    let mut en_map = BTreeMap::new();
    flatten_en_yaml(&en_doc, "", &mut en_map);

    let mut files = Vec::new();
    collect_rs_files(&app_src_dir(), &mut files);
    let mut errors = Vec::new();
    let mut total_calls = 0usize;

    for path in files {
        if path.file_name().is_some_and(|n| n == "guardrails_tests.rs") {
            continue;
        }
        let raw = fs::read_to_string(&path).unwrap();
        let cleaned = strip_comments(&raw);
        let bytes = cleaned.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let is_tr = bytes[i..].starts_with(b"tr!(");
            let is_t = bytes[i..].starts_with(b"t!(");
            if (is_tr || is_t) && (i == 0 || !is_ident_byte(bytes[i - 1])) {
                let open_paren = i + if is_tr { 3 } else { 2 };
                if let Some(close_paren) = find_matching_delim(&cleaned, open_paren, b'(', b')') {
                    let inner = &cleaned[open_paren + 1..close_paren];
                    let args = split_top_level_commas(inner);
                    total_calls += 1;
                    if let Some(first) = args.first()
                        && first.starts_with('"')
                        && first.ends_with('"')
                        && first.len() >= 2
                    {
                        let key = &first[1..first.len() - 1];
                        let line = line_number_at(&cleaned, i);
                        match en_map.get(key) {
                            None => errors.push(format!(
                                "{}:{line}: missing translation key `{key}` in locales/en.yml",
                                path.display()
                            )),
                            Some(en_text) => {
                                let expected_ph = extract_placeholders(en_text);
                                let mut passed_ph = BTreeSet::new();
                                for arg in &args[1..] {
                                    if let Some((lhs, _)) = arg.split_once('=') {
                                        let name = lhs.trim();
                                        if name != "locale"
                                            && !name.is_empty()
                                            && name.bytes().all(is_ident_byte)
                                        {
                                            passed_ph.insert(name.to_string());
                                        }
                                    }
                                }
                                if passed_ph != expected_ph {
                                    errors.push(format!(
                                        "{}:{line}: placeholder mismatch for `{key}`: expected {expected_ph:?}, passed {passed_ph:?}",
                                        path.display()
                                    ));
                                }
                            }
                        }
                    }
                    i = close_paren + 1;
                    continue;
                }
            }
            i += 1;
        }

        // Also validate `(input, "namespace.key")` locale-refresh tables.
        let mut cursor = 0;
        while let Some(rel) = cleaned[cursor..].find("set_placeholder(tr!(key)") {
            let block_start = cursor + rel;
            let search_window_start = cleaned.floor_char_boundary(block_start.saturating_sub(2500));
            let window = &cleaned[search_window_start..block_start];
            let mut s_idx = 0;
            while let Some(q_rel) = window[s_idx..].find('"') {
                let q_start = s_idx + q_rel + 1;
                if let Some(q_end_rel) = window[q_start..].find('"') {
                    let cand = &window[q_start..q_start + q_end_rel];
                    if cand.contains('.')
                        && !cand.contains(' ')
                        && !cand.contains('/')
                        && cand
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
                        && !en_map.contains_key(cand)
                    {
                        let line = line_number_at(&cleaned, search_window_start + q_start);
                        errors.push(format!(
                            "{}:{line}: missing locale-table translation key `{cand}`",
                            path.display()
                        ));
                    }
                    s_idx = q_start + q_end_rel + 1;
                } else {
                    break;
                }
            }
            cursor = block_start + "set_placeholder(tr!(key)".len();
        }
    }

    assert!(total_calls > 500, "expected to scan >500 tr!/t! calls");
    assert!(
        errors.is_empty(),
        "translation call-site guardrail violations:\n{}",
        errors.join("\n")
    );
}

fn icon_variant_to_svg_path(variant: &str) -> String {
    match variant {
        "ArrowDown01" => return "icons/arrow-down-0-1.svg".into(),
        "ArrowDown10" => return "icons/arrow-down-1-0.svg".into(),
        "ArrowUp01" => return "icons/arrow-up-0-1.svg".into(),
        "ArrowUp10" => return "icons/arrow-up-1-0.svg".into(),
        "Grid2x2" => return "icons/grid-2x2.svg".into(),
        "Grid2x2Check" => return "icons/grid-2x2-check.svg".into(),
        "Grid2x2Plus" => return "icons/grid-2x2-plus.svg".into(),
        "Grid2x2X" => return "icons/grid-2x2-x.svg".into(),
        "Grid3x2" => return "icons/grid-3x2.svg".into(),
        "Grid3x3" => return "icons/grid-3x3.svg".into(),
        _ => {}
    }
    let mut out = String::from("icons/");
    let chars: Vec<char> = variant.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if i > 0
            && (ch.is_ascii_uppercase() || (ch.is_ascii_digit() && !chars[i - 1].is_ascii_digit()))
        {
            out.push('-');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out.push_str(".svg");
    out
}

#[test]
fn every_icon_name_and_asset_path_in_ui_resolves_through_app_assets() {
    let mut files = Vec::new();
    collect_rs_files(&app_src_dir(), &mut files);

    let mut icon_variants = BTreeSet::new();
    let mut asset_paths = BTreeSet::new();

    for path in files {
        if path.file_name().is_some_and(|n| n == "guardrails_tests.rs") {
            continue;
        }
        let raw = fs::read_to_string(&path).unwrap();
        let cleaned = strip_comments(&raw);
        let prod = non_test_portion(&cleaned);

        // Scan IconName::<Variant> across the entire file (including tests).
        let mut idx = 0;
        while let Some(rel) = cleaned[idx..].find("IconName::") {
            let start = idx + rel + "IconName::".len();
            let rest = &cleaned[start..];
            let end = rest
                .bytes()
                .take_while(|&b| b.is_ascii_alphanumeric() || b == b'_')
                .count();
            if end > 0 {
                let ident = &rest[..end];
                if ident.as_bytes()[0].is_ascii_uppercase() {
                    icon_variants.insert(ident.to_string());
                }
            }
            idx = start + end;
        }

        // Scan string literals `"icons/*.svg"` and `"logo/*.png"` in production code.
        let mut s_idx = 0;
        while let Some(rel) = prod[s_idx..].find('"') {
            let q_start = s_idx + rel + 1;
            if let Some(q_end_rel) = prod[q_start..].find('"') {
                let lit = &prod[q_start..q_start + q_end_rel];
                if (lit.starts_with("icons/") && lit.ends_with(".svg"))
                    || (lit.starts_with("logo/") && lit.ends_with(".png"))
                {
                    asset_paths.insert(lit.to_string());
                }
                s_idx = q_start + q_end_rel + 1;
            } else {
                break;
            }
        }
    }

    assert!(
        icon_variants.len() >= 20,
        "expected >=20 IconName variants in getcat-app"
    );
    for variant in &icon_variants {
        let svg_path = icon_variant_to_svg_path(variant);
        let bytes = AppAssets
            .load(&svg_path)
            .unwrap_or_else(|e| {
                panic!("IconName::{variant} ({svg_path}) failed to load via AppAssets: {e}")
            })
            .unwrap_or_else(|| {
                panic!("IconName::{variant} ({svg_path}) is not served by AppAssets; add it to ExtraIcons in assets.rs")
            });
        let text = std::str::from_utf8(&bytes).expect("icon SVG must be UTF-8");
        assert!(
            text.starts_with("<svg"),
            "IconName::{variant} ({svg_path}) is not an SVG"
        );
        assert!(
            text.contains(r#"stroke="currentColor""#) || text.contains(r#"fill="currentColor""#),
            "IconName::{variant} ({svg_path}) must use currentColor so dark/light themes render cleanly"
        );
    }

    for path in &asset_paths {
        let bytes = AppAssets
            .load(path)
            .unwrap_or_else(|e| panic!("asset `{path}` failed to load via AppAssets: {e}"))
            .unwrap_or_else(|| panic!("asset `{path}` is not served by AppAssets"));
        if path.ends_with(".svg") {
            let text = std::str::from_utf8(&bytes).expect("SVG asset must be UTF-8");
            assert!(text.starts_with("<svg"), "`{path}` is not an SVG");
            assert!(
                text.contains(r#"stroke="currentColor""#),
                "`{path}` must use stroke=\"currentColor\""
            );
        } else {
            assert!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "`{path}` is not a PNG"
            );
        }
    }
}

#[test]
fn every_icon_only_button_has_an_accessibility_label() {
    let mut files = Vec::new();
    collect_rs_files(&app_src_dir(), &mut files);
    let mut violations = Vec::new();
    let mut scanned = 0usize;

    for path in files {
        if path
            .file_name()
            .is_some_and(|n| n == "tests.rs" || n == "guardrails_tests.rs")
        {
            continue;
        }
        let raw = fs::read_to_string(&path).unwrap();
        let cleaned = strip_comments(&raw);
        let cleaned = non_test_portion(&cleaned);
        let bytes = cleaned.as_bytes();
        let mut idx = 0;

        while let Some(rel) = cleaned[idx..].find("Button::new(") {
            let pos = idx + rel;
            let mut i = pos;
            let mut depth = 0i32;
            let mut end = cleaned.len();
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'"' {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i = (i + 2).min(bytes.len());
                            continue;
                        }
                        if bytes[i] == b'"' {
                            break;
                        }
                        i += 1;
                    }
                } else if matches!(b, b'(' | b'[' | b'{') {
                    depth += 1;
                } else if matches!(b, b')' | b']' | b'}') {
                    depth -= 1;
                    if depth < 0 {
                        end = i;
                        break;
                    }
                    if depth == 0 {
                        let mut j = i + 1;
                        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if j < bytes.len() && bytes[j] == b'.' {
                            i = j;
                            continue;
                        } else {
                            end = i + 1;
                            break;
                        }
                    }
                } else if depth == 0 && matches!(b, b';' | b',') {
                    end = i;
                    break;
                }
                i += 1;
            }

            let snippet = &cleaned[pos..end];
            scanned += 1;
            let head = snippet
                .split(".on_click(")
                .next()
                .unwrap_or(snippet)
                .split(".dropdown_menu(")
                .next()
                .unwrap_or(snippet);
            let has_visible_text =
                head.contains(".label(") || head.contains(".child(") || head.contains(".children(");
            let has_a11y = head.contains(".accessibility_label(");
            if !has_visible_text && !has_a11y {
                let line = line_number_at(cleaned, pos);
                let preview: String = head
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(120)
                    .collect();
                violations.push(format!("{}:{line}: {preview}", path.display()));
            }
            idx = pos + "Button::new(".len();
        }
    }

    assert!(scanned > 200, "expected to scan >200 Button::new calls");
    assert!(
        violations.is_empty(),
        "icon-only Button::new controls missing `.accessibility_label(...)`:\n{}",
        violations.join("\n")
    );
}

#[test]
fn every_persistent_localized_input_placeholder_refreshes_on_locale_change() {
    let mut files = Vec::new();
    collect_rs_files(&app_src_dir(), &mut files);

    let mut created_keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut refreshed_keys: BTreeSet<String> = BTreeSet::new();

    for path in &files {
        if path
            .file_name()
            .is_some_and(|n| n == "tests.rs" || n == "guardrails_tests.rs")
        {
            continue;
        }
        let raw = fs::read_to_string(path).unwrap();
        let cleaned = strip_comments(&raw);
        let cleaned = non_test_portion(&cleaned);

        // Find `(InputState|EditorState)::new(...).placeholder(tr!("key"))`
        for marker in ["InputState::new(", "EditorState::new("] {
            let mut idx = 0;
            while let Some(rel) = cleaned[idx..].find(marker) {
                let start = idx + rel;
                let window_end = cleaned.ceil_char_boundary((start + 320).min(cleaned.len()));
                let window = &cleaned[start..window_end];
                if let Some(ph_rel) = window.find(".placeholder(") {
                    let ph_open = ph_rel + ".placeholder(".len() - 1;
                    if let Some(ph_close) = find_matching_delim(window, ph_open, b'(', b')') {
                        let arg = window[ph_open + 1..ph_close].trim();
                        if let Some(rest) = arg.strip_prefix("tr!(")
                            && let Some(inner) = rest.strip_suffix(')')
                        {
                            let inner = inner.trim();
                            if inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2 {
                                let key = &inner[1..inner.len() - 1];
                                // Ephemeral one-shot `window.open_dialog(...)` local inputs
                                // (outside SettingsDialog) are recreated on every open and
                                // cannot stay open across a Settings language switch.
                                let after_end =
                                    cleaned.ceil_char_boundary((start + 1600).min(cleaned.len()));
                                let after = &cleaned[start..after_end];
                                let next_fn = after
                                    .find("\n    fn ")
                                    .or_else(|| after.find("\n    pub fn "))
                                    .unwrap_or(after.len());
                                let is_ephemeral_dialog =
                                    path.file_name().is_none_or(|n| n != "settings_dialog.rs")
                                        && after[..next_fn].contains("window.open_dialog(");
                                if !is_ephemeral_dialog {
                                    let line = line_number_at(cleaned, start + ph_rel);
                                    created_keys
                                        .entry(key.to_string())
                                        .or_default()
                                        .push(format!("{}:{line}", path.display()));
                                }
                            }
                        }
                    }
                }
                idx = start + marker.len();
            }
        }

        // Collect all keys refreshed via `set_placeholder(tr!("key"), ...)` or via a loop-hoisted
        // local `let <var> = tr!("key"); ... set_placeholder(<var>...)`.
        let mut idx = 0;
        while let Some(rel) = cleaned[idx..].find("set_placeholder(") {
            let call_pos = idx + rel;
            let start = call_pos + "set_placeholder(".len() - 1;
            if let Some(close) = find_matching_delim(cleaned, start, b'(', b')') {
                let inner = &cleaned[start + 1..close];
                if let Some(tr_pos) = inner.find("tr!(") {
                    let tr_open = tr_pos + 3;
                    if let Some(tr_close) = find_matching_delim(inner, tr_open, b'(', b')') {
                        let arg = inner[tr_open + 1..tr_close].trim();
                        if arg.starts_with('"') && arg.ends_with('"') && arg.len() >= 2 {
                            refreshed_keys.insert(arg[1..arg.len() - 1].to_string());
                        }
                    }
                } else {
                    let first_arg = inner.split(',').next().unwrap_or("").trim();
                    let ident = first_arg.split('.').next().unwrap_or("").trim();
                    if !ident.is_empty()
                        && ident
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        let lookback_start =
                            cleaned.floor_char_boundary(call_pos.saturating_sub(800));
                        let lookback = &cleaned[lookback_start..call_pos];
                        let binding = format!("let {ident} = tr!(\"");
                        if let Some(b_pos) = lookback.rfind(&binding) {
                            let key_start = b_pos + binding.len();
                            if let Some(key_end) = lookback[key_start..].find('"') {
                                refreshed_keys
                                    .insert(lookback[key_start..key_start + key_end].to_string());
                            }
                        }
                    }
                }
                idx = close + 1;
            } else {
                break;
            }
        }

        // Also collect keys refreshed via table loops `for (input, key) in [...] { ... set_placeholder(tr!(key), ...) }`
        let mut cursor = 0;
        while let Some(rel) = cleaned[cursor..].find("set_placeholder(tr!(key)") {
            let pos = cursor + rel;
            let start = cleaned.floor_char_boundary(pos.saturating_sub(2500));
            let window = &cleaned[start..pos];
            let mut s_idx = 0;
            while let Some(q_rel) = window[s_idx..].find('"') {
                let q_start = s_idx + q_rel + 1;
                if let Some(q_end_rel) = window[q_start..].find('"') {
                    let cand = &window[q_start..q_start + q_end_rel];
                    if cand.contains('.') && !cand.contains(' ') {
                        refreshed_keys.insert(cand.to_string());
                    }
                    s_idx = q_start + q_end_rel + 1;
                } else {
                    break;
                }
            }
            cursor = pos + "set_placeholder(tr!(key)".len();
        }
    }

    // `url_bar.placeholder` is refreshed via `sync_url_placeholder` (which passes a computed `SharedString`).
    refreshed_keys.insert("url_bar.placeholder".to_string());

    let missing: Vec<String> = created_keys
        .into_iter()
        .filter(|(k, _)| !refreshed_keys.contains(k))
        .map(|(k, locs)| format!("`{k}` at {}", locs.join(", ")))
        .collect();
    assert!(
        missing.is_empty(),
        "persistent InputState/EditorState localized placeholders missing Locale refresh:\n{}",
        missing.join("\n")
    );
}

#[test]
fn no_focus_fragile_window_action_dispatch_or_sheet_builder_reentrancy() {
    let mut files = Vec::new();
    collect_rs_files(&app_src_dir(), &mut files);
    let mut violations = Vec::new();

    for path in files {
        if path
            .file_name()
            .is_some_and(|n| n == "tests.rs" || n == "guardrails_tests.rs")
        {
            continue;
        }
        let raw = fs::read_to_string(&path).unwrap();
        let cleaned = strip_comments(&raw);
        let cleaned = non_test_portion(&cleaned);

        // 1. `window.dispatch_action(...)` is only allowed for GPUI editor-local `Search`
        //    (immediately after focusing the editor); all `getcat::*` actions must dispatch
        //    from a rendered `FocusHandle`.
        let mut idx = 0;
        while let Some(rel) = cleaned[idx..].find("window.dispatch_action(") {
            let pos = idx + rel;
            let open = pos + "window.dispatch_action(".len() - 1;
            if let Some(close) = find_matching_delim(cleaned, open, b'(', b')') {
                let inner = &cleaned[open + 1..close];
                if !inner.contains("Box::new(Search)") {
                    let line = line_number_at(cleaned, pos);
                    violations.push(format!(
                        "{}:{line}: use `focus_handle.dispatch_action(...)` instead of `window.dispatch_action({inner})`",
                        path.display()
                    ));
                }
                idx = close + 1;
            } else {
                break;
            }
        }

        // 2. Sheet builders (`window.open_sheet*`) run during `Root::render` / `Workspace::render`;
        //    calling `workspace.update(cx,` synchronously at the top level of the builder panics
        //    re-entrantly. Only event handlers (`.on_click`, `.on_ok`, `.on_cancel`) or `cx.defer`
        //    may update `Workspace`.
        for marker in ["window.open_sheet(", "window.open_sheet_at("] {
            let mut s_idx = 0;
            while let Some(rel) = cleaned[s_idx..].find(marker) {
                let pos = s_idx + rel;
                let open = pos + marker.len() - 1;
                if let Some(close) = find_matching_delim(cleaned, open, b'(', b')') {
                    let body = &cleaned[open + 1..close];
                    // Strip trailing event callbacks before scanning top-level render body.
                    let render_prefix = body
                        .split(".on_click(")
                        .next()
                        .unwrap_or(body)
                        .split(".on_ok(")
                        .next()
                        .unwrap_or(body)
                        .split(".on_cancel(")
                        .next()
                        .unwrap_or(body)
                        .split("cx.defer")
                        .next()
                        .unwrap_or(body);
                    if render_prefix.contains("workspace.update(")
                        || render_prefix.contains("ws.update(")
                    {
                        let line = line_number_at(cleaned, pos);
                        violations.push(format!(
                            "{}:{line}: synchronous Workspace `.update(...)` inside `{marker}` render builder causes re-entrant borrow panic",
                            path.display()
                        ));
                    }
                    s_idx = close + 1;
                } else {
                    break;
                }
            }
        }
    }

    // 3. Global macOS menu actions must defer `handle.update(...)` via `cx.defer`.
    let main_rs = fs::read_to_string(app_src_dir().join("main.rs")).unwrap();
    if let Some(fn_pos) = main_rs.find("fn ensure_main_window_then(") {
        let end = main_rs.ceil_char_boundary((fn_pos + 1200).min(main_rs.len()));
        let fn_body = &main_rs[fn_pos..end];
        assert!(
            fn_body.contains("cx.defer(") && fn_body.contains("handle.update("),
            "ensure_main_window_then must defer handle.update via cx.defer to avoid re-entrant window update"
        );
    }

    // 4. `main()` must seed bundled Theme font families before `gpui_kit::init(cx)` so
    //    `gpui-component` does not probe its nonexistent sentinel font at startup.
    if let Some(main_pos) = main_rs.find("fn main()") {
        let end = main_rs.ceil_char_boundary((main_pos + 1200).min(main_rs.len()));
        let body = &main_rs[main_pos..end];
        let pre_init_pos = body.find("theme::pre_init(cx)");
        let kit_init_pos = body.find("gpui_kit::init(cx)");
        assert!(
            matches!((pre_init_pos, kit_init_pos), (Some(a), Some(b)) if a < b),
            "main() must call theme::pre_init(cx) before gpui_kit::init(cx)"
        );
    }

    assert!(
        violations.is_empty(),
        "GPUI focus/re-entrancy guardrail violations:\n{}",
        violations.join("\n")
    );
}

#[gpui_kit::test]
fn all_color_schemes_install_matching_syntax_highlight_luminance_in_light_and_dark_modes(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::install(cx);

        for &scheme in &ColorScheme::ALL {
            theme::apply_color_scheme(scheme, cx);

            Theme::change(ThemeMode::Light, None, cx);
            let light_bg = cx
                .theme()
                .highlight_theme
                .style
                .editor_background
                .unwrap_or_else(|| panic!("{scheme:?} light missing editor_background"));
            assert!(
                light_bg.l > 0.5,
                "{scheme:?} light editor_background must be light (l={})",
                light_bg.l
            );
            assert!(
                cx.theme().selection.a > 0.0,
                "{scheme:?} light selection highlight must be visible"
            );

            Theme::change(ThemeMode::Dark, None, cx);
            let dark_bg = cx
                .theme()
                .highlight_theme
                .style
                .editor_background
                .unwrap_or_else(|| panic!("{scheme:?} dark missing editor_background"));
            assert!(
                dark_bg.l < 0.5,
                "{scheme:?} dark editor_background must be dark (l={})",
                dark_bg.l
            );
            assert!(
                cx.theme().selection.a > 0.0,
                "{scheme:?} dark selection highlight must be visible"
            );
        }
    });
}
