//! Route compilation, matching, example selection, and per-hit variable expansion for the local
//! HTTP mock server.

use std::collections::{HashMap, HashSet};

use percent_encoding::percent_decode_str;

use crate::folders::{Collections, effective};
use crate::model::{Method, ResponseExample, SavedRequest, Ulid, VariableSets};
use crate::vars::{Resolver, apply_pipe};

/// A single path segment in a compiled mock route template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSegment {
    /// Exact literal segment (e.g. `users`).
    Literal(String),
    /// Full path parameter segment (e.g. `{id}`).
    Param(String),
    /// Segment with literal prefix/suffix around a `{param}` (e.g. `{id}.json` or `item-{id}`).
    Affix {
        prefix: String,
        param: String,
        suffix: String,
    },
}

/// A compiled mock route derived from a [`SavedRequest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockRoute {
    pub request_id: Ulid,
    pub request_name: String,
    pub method: Method,
    pub path_template: String,
    pub segments: Vec<PathSegment>,
    pub folder_chain: Vec<Ulid>,
    pub examples: Vec<ResponseExample>,
    literal_count: usize,
    order_index: usize,
}

/// Per-hit request attributes captured for `{{$request.*}}` template substitution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestOverlay {
    pub method: String,
    pub path: String,
    pub path_params: HashMap<String, String>,
    pub query_params: HashMap<String, String>,
    /// Lowercased header name -> value (first occurrence).
    pub headers: HashMap<String, String>,
}

impl RequestOverlay {
    /// Builds a [`RequestOverlay`] from incoming HTTP request components and matched path params.
    pub fn from_hit(
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &[(String, String)],
        path_params: HashMap<String, String>,
    ) -> Self {
        let mut query_params = HashMap::new();
        if let Some(q) = query {
            for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
                query_params
                    .entry(k.into_owned())
                    .or_insert_with(|| v.into_owned());
            }
        }
        let mut header_map = HashMap::new();
        for (k, v) in headers {
            header_map
                .entry(k.trim().to_ascii_lowercase())
                .or_insert_with(|| v.clone());
        }
        Self {
            method: method.to_ascii_uppercase(),
            path: path.to_string(),
            path_params,
            query_params,
            headers: header_map,
        }
    }

    /// Resolves a `$request.*` expression (without outer `{{ }}` or pipes).
    pub fn lookup(&self, expr: &str) -> Option<&str> {
        if expr == "$request.method" {
            return Some(self.method.as_str());
        }
        if expr == "$request.path" {
            return Some(self.path.as_str());
        }
        if let Some(name) = expr.strip_prefix("$request.path.") {
            return self.path_params.get(name).map(String::as_str);
        }
        if let Some(name) = expr.strip_prefix("$request.query.") {
            return self.query_params.get(name).map(String::as_str);
        }
        if let Some(name) = expr.strip_prefix("$request.header.") {
            return self
                .headers
                .get(&name.trim().to_ascii_lowercase())
                .map(String::as_str);
        }
        None
    }
}

/// Output of matching and rendering a mock response for a single HTTP hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedMockResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub matched_request_name: Option<String>,
}

/// Compiled mock router holding all candidate HTTP routes and workspace variable context.
#[derive(Debug, Clone)]
pub struct MockRouter {
    routes: Vec<MockRoute>,
    sets: VariableSets,
    env_id: Option<Ulid>,
}

impl MockRouter {
    /// Compiles saved HTTP requests into matchable mock routes.
    ///
    /// When `folder_filter` is `Some(root)`, only requests inside `root` and its descendants are
    /// included (in sidebar order). When `None`, all saved HTTP requests in the workspace are
    /// compiled in deterministic sidebar order.
    pub fn compile(
        collections: &Collections,
        requests: &[SavedRequest],
        sets: &VariableSets,
        folder_filter: Option<Ulid>,
        env_id: Option<Ulid>,
    ) -> Self {
        let ordered = collect_ordered_http_requests(collections, requests, folder_filter);
        let mut routes = Vec::with_capacity(ordered.len());

        for (order_index, req) in ordered.into_iter().enumerate() {
            let folder_chain = collections.chain(req.folder);
            let config_chain = collections.config_chain(req.folder);
            let (composed, _) = effective::compose(req.draft.clone(), &config_chain);

            let ctx = sets.context_for_env(&folder_chain, env_id);
            let mut resolver = Resolver::new(&ctx);
            let resolved_url = resolver.resolve(&composed.url).into_owned();
            let path_template = extract_route_path(&resolved_url);
            let segments = parse_path_segments(&path_template);
            let literal_count = segments
                .iter()
                .filter(|seg| matches!(seg, PathSegment::Literal(_)))
                .count();

            routes.push(MockRoute {
                request_id: req.id,
                request_name: req.name.clone(),
                method: composed.method,
                path_template,
                segments,
                folder_chain,
                examples: req.examples.clone(),
                literal_count,
                order_index,
            });
        }

        // More specific literal routes take precedence over parameterized templates; ties keep
        // deterministic sidebar order.
        routes.sort_by(|a, b| {
            b.literal_count
                .cmp(&a.literal_count)
                .then_with(|| a.order_index.cmp(&b.order_index))
        });

        Self {
            routes,
            sets: sets.clone(),
            env_id,
        }
    }

    /// Returns all compiled routes in precedence order.
    pub fn routes(&self) -> &[MockRoute] {
        &self.routes
    }

    /// Attempts to match an incoming HTTP method and path against the compiled routes, returning
    /// the matched route and captured `{param}` values.
    pub fn match_route<'a>(
        &'a self,
        method: &str,
        path: &str,
    ) -> Option<(&'a MockRoute, HashMap<String, String>)> {
        let parsed_method = Method::parse(method)?;
        let incoming: Vec<&str> = split_normalized_segments(path).collect();

        for route in &self.routes {
            if route.method != parsed_method {
                continue;
            }
            if let Some(params) = match_segments(&route.segments, &incoming) {
                return Some((route, params));
            }
        }
        None
    }

    /// Matches an incoming request and renders its mock HTTP response (including dynamic variable
    /// expansion and request overlay substitution).
    pub fn handle_request(
        &self,
        method: &str,
        path: &str,
        query: Option<&str>,
        headers: &[(String, String)],
    ) -> RenderedMockResponse {
        let Some((route, path_params)) = self.match_route(method, path) else {
            let body = serde_json::json!({
                "error": "no mock route matched",
                "method": method.to_ascii_uppercase(),
                "path": path,
            })
            .to_string();
            return RenderedMockResponse {
                status: 404,
                headers: vec![(
                    "Content-Type".to_string(),
                    "application/json; charset=utf-8".to_string(),
                )],
                body: body.into_bytes(),
                matched_request_name: None,
            };
        };

        let overlay = RequestOverlay::from_hit(method, path, query, headers, path_params);
        let mock_example = overlay.headers.get("x-mock-example").map(String::as_str);
        let mock_status = overlay.headers.get("x-mock-status").map(String::as_str);

        let ctx = self.sets.context_for_env(&route.folder_chain, self.env_id);
        let mut resolver = Resolver::new(&ctx);

        match select_example(&route.examples, mock_example, mock_status) {
            Some(example) => {
                let status = normalize_status(example.status);
                let expanded_body = resolve_mock_template(&example.body, &mut resolver, &overlay);
                let mut out_headers = Vec::with_capacity(example.headers.len() + 1);
                let mut has_content_type = false;

                for (name, value) in &example.headers {
                    let trimmed = name.trim();
                    if trimmed.is_empty() || is_framing_header(trimmed) {
                        continue;
                    }
                    if trimmed.eq_ignore_ascii_case("content-type") {
                        has_content_type = true;
                    }
                    let expanded_val = resolve_mock_template(value, &mut resolver, &overlay);
                    out_headers.push((trimmed.to_string(), expanded_val));
                }

                if !has_content_type {
                    out_headers.push((
                        "Content-Type".to_string(),
                        guess_response_content_type(&expanded_body).to_string(),
                    ));
                }

                RenderedMockResponse {
                    status,
                    headers: out_headers,
                    body: expanded_body.into_bytes(),
                    matched_request_name: Some(route.request_name.clone()),
                }
            }
            None => {
                let body = serde_json::json!({
                    "mock": true,
                    "request": route.request_name,
                })
                .to_string();
                RenderedMockResponse {
                    status: 200,
                    headers: vec![(
                        "Content-Type".to_string(),
                        "application/json; charset=utf-8".to_string(),
                    )],
                    body: body.into_bytes(),
                    matched_request_name: Some(route.request_name.clone()),
                }
            }
        }
    }
}

/// Selects a [`ResponseExample`] by `x-mock-example` name, then `x-mock-status` code, else first.
pub fn select_example<'a>(
    examples: &'a [ResponseExample],
    mock_example_header: Option<&str>,
    mock_status_header: Option<&str>,
) -> Option<&'a ResponseExample> {
    if let Some(target_name) = mock_example_header.map(str::trim).filter(|s| !s.is_empty())
        && let Some(found) = examples
            .iter()
            .find(|e| e.name.trim().eq_ignore_ascii_case(target_name))
    {
        return Some(found);
    }

    if let Some(code) = mock_status_header
        .map(str::trim)
        .and_then(|s| s.parse::<u16>().ok())
        && let Some(found) = examples.iter().find(|e| normalize_status(e.status) == code)
    {
        return Some(found);
    }

    examples.first()
}

/// Resolves workspace/environment `{{var}}`, Faker `{{$...}}` dynamic variables, and per-hit
/// `{{$request.path.*}}` / `{{$request.query.*}}` / `{{$request.header.*}}` overlay tokens.
///
/// Workspace and dynamic variables are resolved first via [`Resolver`], and `$request.*` tokens
/// are substituted in a second pass so untrusted request parameters are never re-expanded as
/// templates.
pub fn resolve_mock_template(
    input: &str,
    resolver: &mut Resolver<'_>,
    overlay: &RequestOverlay,
) -> String {
    let after_vars = resolver.resolve(input);
    if !after_vars.contains("{{") {
        return after_vars.into_owned();
    }
    expand_request_overlay(&after_vars, overlay)
}

fn expand_request_overlay(input: &str, overlay: &RequestOverlay) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = after[..end].trim();
        let token = &rest[start..start + 2 + end + 2];

        let (expr, pipes) = match inner.split_once('|') {
            Some((head, tail)) => (head.trim(), Some(tail)),
            None => (inner, None),
        };

        if let Some(mut val) = overlay.lookup(expr).map(str::to_string) {
            let mut ok = true;
            if let Some(pipe_chain) = pipes {
                for pipe in pipe_chain.split('|') {
                    match apply_pipe(&val, pipe) {
                        Some(next) => val = next,
                        None => {
                            ok = false;
                            break;
                        }
                    }
                }
            }
            if ok {
                out.push_str(&val);
            } else {
                out.push_str(token);
            }
        } else {
            out.push_str(token);
        }

        rest = &after[end + 2..];
    }

    out.push_str(rest);
    out
}

/// Extracts the normalized path template (starting with `/`, without query or fragment) from a
/// request URL that may include a scheme+host, an unresolved `{{base_url}}` prefix, or a bare path.
pub fn extract_route_path(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return "/".to_string();
    }
    let without_qf = trimmed.split(['?', '#']).next().unwrap_or("");
    if without_qf.is_empty() {
        return "/".to_string();
    }

    let path_part = if let Some((scheme, rest)) = without_qf.split_once("://")
        && is_valid_scheme(scheme)
    {
        match rest.find('/') {
            Some(ix) => &rest[ix..],
            None => "/",
        }
    } else if without_qf.starts_with('/') {
        without_qf
    } else if let Some(after_var) = strip_leading_var_host(without_qf) {
        after_var
    } else {
        match without_qf.find('/') {
            Some(ix) => &without_qf[ix..],
            None => "/",
        }
    };

    normalize_path(path_part)
}

fn is_valid_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn strip_leading_var_host(s: &str) -> Option<&str> {
    if !s.starts_with("{{") {
        return None;
    }
    let close = s.find("}}")?;
    let tail = &s[close + 2..];
    if tail.is_empty() {
        Some("/")
    } else if tail.starts_with('/') {
        Some(tail)
    } else {
        tail.find('/').map(|ix| &tail[ix..]).or(Some("/"))
    }
}

fn normalize_path(path: &str) -> String {
    let segments: Vec<&str> = split_normalized_segments(path).collect();
    if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    }
}

fn split_normalized_segments(path: &str) -> impl Iterator<Item = &str> {
    path.split('/').filter(|s| !s.is_empty())
}

fn parse_path_segments(path: &str) -> Vec<PathSegment> {
    split_normalized_segments(path)
        .map(parse_single_segment)
        .collect()
}

fn parse_single_segment(seg: &str) -> PathSegment {
    if let Some(open) = seg.find('{')
        && let Some(rel_close) = seg[open + 1..].find('}')
    {
        let close = open + 1 + rel_close;
        let name = &seg[open + 1..close];
        if !name.is_empty() && !name.contains('{') && !seg[close + 1..].contains('{') {
            if open == 0 && close + 1 == seg.len() {
                return PathSegment::Param(name.to_string());
            }
            return PathSegment::Affix {
                prefix: seg[..open].to_string(),
                param: name.to_string(),
                suffix: seg[close + 1..].to_string(),
            };
        }
    }
    PathSegment::Literal(seg.to_string())
}

fn match_segments(template: &[PathSegment], incoming: &[&str]) -> Option<HashMap<String, String>> {
    if template.len() != incoming.len() {
        return None;
    }
    let mut params = HashMap::new();
    for (seg, raw_val) in template.iter().zip(incoming.iter()) {
        let decoded = percent_decode_str(raw_val).decode_utf8_lossy();
        match seg {
            PathSegment::Literal(lit) => {
                if decoded != lit.as_str() && *raw_val != lit.as_str() {
                    return None;
                }
            }
            PathSegment::Param(name) => {
                params.insert(name.clone(), decoded.into_owned());
            }
            PathSegment::Affix {
                prefix,
                param,
                suffix,
            } => {
                let inner = decoded
                    .strip_prefix(prefix.as_str())?
                    .strip_suffix(suffix.as_str())?;
                if inner.is_empty() {
                    return None;
                }
                params.insert(param.clone(), inner.to_string());
            }
        }
    }
    Some(params)
}

fn collect_ordered_http_requests<'a>(
    collections: &Collections,
    requests: &'a [SavedRequest],
    folder_filter: Option<Ulid>,
) -> Vec<&'a SavedRequest> {
    let mut by_folder: HashMap<Option<Ulid>, Vec<&'a SavedRequest>> = HashMap::new();
    for req in requests {
        if !req.draft.resolved_kind().is_http() {
            continue;
        }
        let bucket = req.folder.filter(|id| collections.get(*id).is_some());
        by_folder.entry(bucket).or_default().push(req);
    }
    for list in by_folder.values_mut() {
        list.sort_by(|a, b| {
            crate::folders::cmp_ignore_case(&a.name, &b.name).then_with(|| a.id.cmp(&b.id))
        });
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    match folder_filter {
        Some(root) => {
            if collections.get(root).is_some() {
                walk_folder(collections, root, &by_folder, &mut seen, &mut out);
            }
        }
        None => {
            for top in collections.children(None) {
                walk_folder(collections, top.id, &by_folder, &mut seen, &mut out);
            }
            if let Some(unfiled) = by_folder.get(&None) {
                out.extend(unfiled.iter().copied());
            }
        }
    }
    out
}

fn walk_folder<'a>(
    collections: &Collections,
    folder: Ulid,
    by_folder: &HashMap<Option<Ulid>, Vec<&'a SavedRequest>>,
    seen: &mut HashSet<Ulid>,
    out: &mut Vec<&'a SavedRequest>,
) {
    if !seen.insert(folder) {
        return;
    }
    for child in collections.children(Some(folder)) {
        walk_folder(collections, child.id, by_folder, seen, out);
    }
    if let Some(list) = by_folder.get(&Some(folder)) {
        out.extend(list.iter().copied());
    }
}

fn normalize_status(status: u16) -> u16 {
    if (100..=599).contains(&status) {
        status
    } else {
        200
    }
}

fn is_framing_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("keep-alive")
}

fn guess_response_content_type(body: &str) -> &'static str {
    let trimmed = body.trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
    {
        "application/json; charset=utf-8"
    } else {
        "text/plain; charset=utf-8"
    }
}
