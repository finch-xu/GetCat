//! 响应状态机与"已准备好可直接渲染"的响应视图（三档选档在后台线程完成）。

use std::{
    any::Any,
    cell::RefCell,
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use getcat_core::body::pretty::{pretty_json_to_text_doc, pretty_json_to_text_doc_with};
use getcat_core::body::spill::HEAD_BYTES;
use getcat_core::body::text::{TextDoc, trim_partial_utf8};
use getcat_core::body::tier::{ViewTier, select_tier};
use getcat_core::body::xml_pretty::{pretty_xml_to_text_doc, pretty_xml_to_text_doc_with};
use getcat_core::detect::{
    ContentKind, ImageFormat as DetectedImageFormat, SNIFF_LEN, detect, detect_image_format,
    image_dimensions,
};
use getcat_core::folders::effective::ScriptUnit;
use getcat_core::http::{BodyStore, RequestError, Timeline};
use getcat_core::llm::{self, LlmReport};
use getcat_core::model::{PostOp, PreOp, ResponseMeta, Ulid, VariableSets};
use getcat_core::ops::{self, OpOutcome, PostReport};
use getcat_core::script::{self, ScriptRunOutcome};
use getcat_core::sse::{self, LlmStream, SseEventCategory, SseParser, Usage};
use gpui_kit::{Entity, Image as GpuiImage, ImageFormat as GpuiImageFormat, SharedString, Task};

use crate::ui::response_pane::SseLiveView;

/// Maximum JSON response size eagerly pretty-printed on arrival (16 MiB).
///
/// Larger in-memory JSON responses open immediately in Virtual Raw with zero-copy `Bytes`
/// sharing (~1x memory overhead); switching to Pretty triggers on-demand background formatting.
pub const PRETTY_AUTO_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Maximum JSON size re-formatted synchronously when re-hydrating a reactivated tab (2 MiB).
/// Larger JSON responses re-hydrate `pretty` on a background thread so tab switches never hitch.
pub(crate) const PRETTY_SYNC_REHYDRATE_MAX_BYTES: usize = 2 * 1024 * 1024;

/// Maximum in-memory image / SVG payload size prepared for native GPU preview (32 MiB).
pub const IMAGE_PREVIEW_MAX_BYTES: usize = 32 * 1024 * 1024;

/// Maximum JSON size extracted synchronously into a `JsonTable` when switching to Table mode
/// (256 KiB). Larger candidate JSON arrays extract on a cancellable background thread.
pub(crate) const JSON_TABLE_SYNC_MAX_BYTES: usize = 256 * 1024;

/// Maximum row count extracted for the virtualized JSON array Table view.
pub const JSON_TABLE_MAX_ROWS: usize = 10_000;

/// Maximum column count extracted for the virtualized JSON array Table view.
pub const JSON_TABLE_MAX_COLS: usize = 64;

/// Maximum characters kept per cell in the JSON Table view to preserve uniform row layout.
const JSON_TABLE_CELL_MAX_CHARS: usize = 160;

/// Prepared native GPU image / SVG preview built off the UI thread.
#[derive(Clone)]
pub struct ImageView {
    pub format: DetectedImageFormat,
    pub image: Arc<GpuiImage>,
    pub dimensions: Option<(u32, u32)>,
    pub byte_len: usize,
}

impl ImageView {
    fn prepare(format: DetectedImageFormat, bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > IMAGE_PREVIEW_MAX_BYTES {
            return None;
        }
        let dimensions = image_dimensions(format, bytes);
        let gpui_fmt = match format {
            DetectedImageFormat::Png => GpuiImageFormat::Png,
            DetectedImageFormat::Jpeg => GpuiImageFormat::Jpeg,
            DetectedImageFormat::Webp => GpuiImageFormat::Webp,
            DetectedImageFormat::Gif => GpuiImageFormat::Gif,
            DetectedImageFormat::Svg => GpuiImageFormat::Svg,
            DetectedImageFormat::Bmp => GpuiImageFormat::Bmp,
        };
        let image = Arc::new(GpuiImage::from_bytes(gpui_fmt, bytes.to_vec()));
        Some(Self {
            format,
            image,
            dimensions,
            byte_len: bytes.len(),
        })
    }
}

/// Active display mode for image and SVG responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MediaViewMode {
    /// Native GPU image or SVG preview (default when `ResponseView::image` is present).
    #[default]
    Preview,
    /// Hex viewer for raster images, or Pretty/Raw XML source for SVG.
    Source,
}

/// Active display mode for JSON responses that also have a tabular array view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JsonBodyMode {
    /// Standard text mode (Pretty / Raw).
    #[default]
    Text,
    /// Virtualized table view for a top-level JSON array of objects.
    Table,
}

/// Tabular projection of a non-empty top-level JSON array of objects (`[{...}, ...]`).
///
/// Preserves the exact wire insertion order of top-level keys across objects (up to
/// [`JSON_TABLE_MAX_COLS`] columns) and extracts up to [`JSON_TABLE_MAX_ROWS`] rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonTable {
    pub columns: Arc<[SharedString]>,
    pub col_widths: Arc<[u16]>,
    pub rows: Arc<[Box<[SharedString]>]>,
    pub truncated_rows: bool,
    pub truncated_cols: bool,
}

impl JsonTable {
    /// Lightweight O(1) prefix sniff used during response preparation to decide whether to show
    /// the Table mode toggle without eagerly scanning or allocating up to 10,000 × 64 cells.
    pub fn may_be_table(bytes: &[u8]) -> bool {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        if bytes.len() > PRETTY_AUTO_MAX_BYTES {
            return false;
        }
        let mut cursor = JsonCursor { bytes, pos: 0 };
        cursor.skip_ws();
        if !cursor.eat(b'[') {
            return false;
        }
        cursor.skip_ws();
        if !cursor.eat(b'{') {
            return false;
        }
        cursor.skip_ws();
        if cursor.eat(b'}') {
            // Reject `[{}]` (single empty object has zero columns), while allowing `[{}, {"a":1}]`.
            cursor.skip_ws();
            return cursor.peek() == Some(b',');
        }
        cursor.peek() == Some(b'"')
    }

    /// Extracts a `JsonTable` from JSON bytes without cancellation.
    #[cfg(test)]
    pub fn extract(bytes: &[u8]) -> Option<JsonTable> {
        Self::extract_cancellable(bytes, || false).flatten()
    }

    /// Cancellable extraction: returns `None` if cancelled, `Some(None)` if input is not a
    /// non-empty JSON array of objects, or `Some(Some(table))` on success.
    pub fn extract_cancellable(
        bytes: &[u8],
        mut should_cancel: impl FnMut() -> bool,
    ) -> Option<Option<JsonTable>> {
        if should_cancel() {
            return None;
        }
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        // Fast reject: skip anything whose first non-whitespace byte is not '['.
        let Some(&first) = bytes.iter().find(|b| !b.is_ascii_whitespace()) else {
            return Some(None);
        };
        if first != b'[' {
            return Some(None);
        }
        if std::str::from_utf8(bytes).is_err() {
            return Some(None);
        }

        let mut cursor = JsonCursor { bytes, pos: 0 };
        cursor.skip_ws();
        if !cursor.eat(b'[') {
            return Some(None);
        }
        cursor.skip_ws();
        if cursor.eat(b']') {
            // Empty array `[]` does not qualify for table view.
            return Some(None);
        }

        let mut col_names: Vec<String> = Vec::new();
        let mut col_index: HashMap<String, usize> = HashMap::new();
        let mut sparse_rows: Vec<Vec<(usize, SharedString)>> = Vec::new();
        let mut truncated_rows = false;
        let mut truncated_cols = false;
        let mut seen_objects: usize = 0;

        loop {
            if seen_objects.is_multiple_of(512) && should_cancel() {
                return None;
            }
            cursor.skip_ws();
            if cursor.peek() != Some(b'{') {
                // Element is not a JSON object -> not a uniform array of objects.
                return Some(None);
            }

            if sparse_rows.len() < JSON_TABLE_MAX_ROWS {
                let mut row_cells: Vec<(usize, SharedString)> = Vec::new();
                if !cursor.parse_object_row(
                    &mut col_names,
                    &mut col_index,
                    &mut row_cells,
                    &mut truncated_cols,
                ) {
                    return Some(None);
                }
                sparse_rows.push(row_cells);
            } else {
                truncated_rows = true;
                if !cursor.skip_object() {
                    return Some(None);
                }
            }
            seen_objects += 1;

            cursor.skip_ws();
            if cursor.eat(b',') {
                continue;
            }
            if cursor.eat(b']') {
                break;
            }
            return Some(None);
        }

        cursor.skip_ws();
        if cursor.pos != cursor.bytes.len() {
            return Some(None);
        }
        if sparse_rows.is_empty() || col_names.is_empty() {
            return Some(None);
        }
        if should_cancel() {
            return None;
        }

        let num_cols = col_names.len();
        let mut max_chars: Vec<usize> = col_names
            .iter()
            .map(|c| c.chars().count().clamp(6, 36))
            .collect();
        let mut dense_rows: Vec<Box<[SharedString]>> = Vec::with_capacity(sparse_rows.len());
        for (row_ix, sparse) in sparse_rows.into_iter().enumerate() {
            if row_ix.is_multiple_of(1024) && should_cancel() {
                return None;
            }
            let mut dense = vec![SharedString::default(); num_cols];
            for (col_ix, val) in sparse {
                if row_ix < 128 {
                    let len = val.chars().count().min(36);
                    if len > max_chars[col_ix] {
                        max_chars[col_ix] = len;
                    }
                }
                dense[col_ix] = val;
            }
            dense_rows.push(dense.into_boxed_slice());
        }

        let col_widths: Arc<[u16]> = max_chars
            .into_iter()
            .map(|chars| ((chars as u16).saturating_mul(8).saturating_add(28)).clamp(96, 280))
            .collect();
        let columns: Arc<[SharedString]> = col_names.into_iter().map(SharedString::from).collect();

        Some(Some(JsonTable {
            columns,
            col_widths,
            rows: dense_rows.into(),
            truncated_rows,
            truncated_cols,
        }))
    }
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    #[inline]
    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// Parses one JSON object `{ "k": v, ... }`, registering keys in exact insertion order.
    fn parse_object_row(
        &mut self,
        col_names: &mut Vec<String>,
        col_index: &mut HashMap<String, usize>,
        out_cells: &mut Vec<(usize, SharedString)>,
        truncated_cols: &mut bool,
    ) -> bool {
        if !self.eat(b'{') {
            return false;
        }
        self.skip_ws();
        if self.eat(b'}') {
            return true;
        }

        loop {
            self.skip_ws();
            let Some(key_slice) = self.capture_string_slice() else {
                return false;
            };
            let Ok(key) = serde_json::from_slice::<String>(key_slice) else {
                return false;
            };
            self.skip_ws();
            if !self.eat(b':') {
                return false;
            }
            self.skip_ws();
            let Some(val_slice) = self.capture_value_slice() else {
                return false;
            };

            let target_col = if let Some(&ix) = col_index.get(&key) {
                Some(ix)
            } else if col_names.len() < JSON_TABLE_MAX_COLS {
                let ix = col_names.len();
                col_names.push(key.clone());
                col_index.insert(key, ix);
                Some(ix)
            } else {
                *truncated_cols = true;
                None
            };

            if let Some(col_ix) = target_col {
                let Some(formatted) = format_json_cell(val_slice) else {
                    return false;
                };
                if let Some(existing) = out_cells.iter_mut().find(|(ix, _)| *ix == col_ix) {
                    existing.1 = formatted;
                } else {
                    out_cells.push((col_ix, formatted));
                }
            } else if serde_json::from_slice::<serde_json::Value>(val_slice).is_err() {
                return false;
            }

            self.skip_ws();
            if self.eat(b',') {
                continue;
            }
            return self.eat(b'}');
        }
    }

    fn skip_object(&mut self) -> bool {
        if !self.eat(b'{') {
            return false;
        }
        self.skip_ws();
        if self.eat(b'}') {
            return true;
        }
        loop {
            self.skip_ws();
            if self.capture_string_slice().is_none() {
                return false;
            }
            self.skip_ws();
            if !self.eat(b':') {
                return false;
            }
            self.skip_ws();
            if self.capture_value_slice().is_none() {
                return false;
            }
            self.skip_ws();
            if self.eat(b',') {
                continue;
            }
            return self.eat(b'}');
        }
    }

    fn capture_string_slice(&mut self) -> Option<&'a [u8]> {
        let start = self.pos;
        if !self.eat(b'"') {
            return None;
        }
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            match b {
                b'\\' => {
                    if self.pos >= self.bytes.len() {
                        return None;
                    }
                    self.pos += 1;
                }
                b'"' => return Some(&self.bytes[start..self.pos]),
                0x00..=0x1F => return None,
                _ => {}
            }
        }
        None
    }

    fn capture_value_slice(&mut self) -> Option<&'a [u8]> {
        let start = self.pos;
        let first = self.peek()?;
        match first {
            b'"' => self.capture_string_slice(),
            b'{' | b'[' => {
                let mut stack: Vec<u8> = vec![if first == b'{' { b'}' } else { b']' }];
                self.pos += 1;
                let mut in_str = false;
                while let Some(&b) = self.bytes.get(self.pos) {
                    self.pos += 1;
                    if in_str {
                        match b {
                            b'\\' => {
                                if self.pos >= self.bytes.len() {
                                    return None;
                                }
                                self.pos += 1;
                            }
                            b'"' => in_str = false,
                            0x00..=0x1F => return None,
                            _ => {}
                        }
                        continue;
                    }
                    match b {
                        b'"' => in_str = true,
                        b'{' => stack.push(b'}'),
                        b'[' => stack.push(b']'),
                        b'}' | b']' => {
                            if stack.pop() != Some(b) {
                                return None;
                            }
                            if stack.is_empty() {
                                return Some(&self.bytes[start..self.pos]);
                            }
                        }
                        _ => {}
                    }
                }
                None
            }
            _ => {
                while let Some(&b) = self.bytes.get(self.pos) {
                    if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
                (self.pos > start).then(|| &self.bytes[start..self.pos])
            }
        }
    }
}

fn format_json_cell(val_slice: &[u8]) -> Option<SharedString> {
    let first = *val_slice.first()?;
    let text = match first {
        b'"' => {
            let s: String = serde_json::from_slice(val_slice).ok()?;
            sanitize_table_cell(&s)
        }
        b'{' | b'[' => {
            let v: serde_json::Value = serde_json::from_slice(val_slice).ok()?;
            sanitize_table_cell(&v.to_string())
        }
        _ => {
            if val_slice == b"null" {
                "null".to_string()
            } else if val_slice == b"true" {
                "true".to_string()
            } else if val_slice == b"false" {
                "false".to_string()
            } else {
                // Validate numeric literal via serde_json so malformed tokens fail cleanly.
                let _: serde_json::Number = serde_json::from_slice(val_slice).ok()?;
                std::str::from_utf8(val_slice).ok()?.to_string()
            }
        }
    };
    Some(SharedString::from(text))
}

fn sanitize_table_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(JSON_TABLE_CELL_MAX_CHARS + 4));
    let mut chars = 0usize;
    let mut truncated = false;
    let mut prev_cr = false;
    for ch in raw.chars() {
        if chars >= JSON_TABLE_CELL_MAX_CHARS {
            truncated = true;
            break;
        }
        match ch {
            '\r' => {
                out.push('⏎');
                chars += 1;
                prev_cr = true;
            }
            '\n' => {
                if !prev_cr {
                    out.push('⏎');
                    chars += 1;
                }
                prev_cr = false;
            }
            _ => {
                out.push(ch);
                chars += 1;
                prev_cr = false;
            }
        }
    }
    if truncated {
        out.push('…');
    }
    out
}

/// 一份可渲染的文本：A 档交给 Editor（整段文本），B/C 档交给虚拟列表（按行切片）。
/// 通过 `Arc<TextDoc>` 与渲染闭包共享，每帧只 clone Arc。
#[derive(Debug, Clone)]
pub struct PreparedDoc {
    pub doc: Arc<TextDoc>,
    pub tier: ViewTier,
    shared: Arc<OnceLock<SharedString>>,
}

impl PreparedDoc {
    fn new(doc: TextDoc, spilled: bool) -> PreparedDoc {
        let tier = if spilled {
            ViewTier::Preview
        } else {
            select_tier(doc.len_bytes(), doc.line_count())
        };
        PreparedDoc {
            doc: Arc::new(doc),
            tier,
            shared: Arc::new(OnceLock::new()),
        }
    }

    /// Editor 用的整段文本：只在 A 档（≤ 5 MiB）写入编辑器时调用，拷贝一次。
    pub fn shared_text(&self) -> SharedString {
        self.shared
            .get_or_init(|| SharedString::from(self.doc.text().to_string()))
            .clone()
    }

    /// Drops the cached `SharedString` copy when a background tab dehydrates.
    pub fn clear_shared_cache(&mut self) {
        self.shared = Arc::new(OnceLock::new());
    }
}

pub struct ResponseView {
    pub meta: ResponseMeta,
    pub kind: ContentKind,
    /// Raw text document. For non-SSE JSON/XML/HTML responses <= `PRETTY_AUTO_MAX_BYTES`,
    /// deferred (`None`) until the user switches to Raw and built zero-copy from
    /// `BodyStore::memory_bytes()`.
    pub raw: Option<PreparedDoc>,
    /// Pretty-printed JSON, XML, or HTML; `None` for plain text/binary, spilled responses,
    /// > `PRETTY_AUTO_MAX_BYTES` until requested on demand, or while dehydrated in a background tab.
    pub pretty: Option<PreparedDoc>,
    /// True when this response is in-memory non-SSE JSON, XML, or HTML that supports on-demand
    /// async Pretty/Raw switching (even if `pretty` was deferred above `PRETTY_AUTO_MAX_BYTES` or
    /// dehydrated).
    pub(crate) can_pretty: bool,
    /// True when `pretty` was dropped during background tab dehydration and should be
    /// re-materialized from `BodyStore` when the tab becomes active again.
    pub(crate) pretty_dehydrated: bool,
    /// Prepared native GPU image / SVG preview (up to [`IMAGE_PREVIEW_MAX_BYTES`] in memory).
    pub image: Option<ImageView>,
    /// Active display mode when `image` is present (`Preview` vs `Hex` / `Raw` source).
    pub media_mode: MediaViewMode,
    /// Lazily built tabular projection when the response is an in-memory JSON array of objects.
    /// Built on first switch to Table mode and released when the tab dehydrates.
    pub json_table: Option<JsonTable>,
    /// True when the response passed [`JsonTable::may_be_table`] and may be projected lazily.
    pub(crate) can_json_table: bool,
    /// Active display mode when `json_table` is available (`Text` vs `Table`).
    pub json_mode: JsonBodyMode,
    /// SSE 响应的事件视图（Content-Type 为 text/event-stream 且未落盘时）
    pub sse: Option<SseView>,
    /// Structured LLM analysis for non-streaming `application/json` LLM responses.
    pub llm_json: Option<LlmJsonView>,
    /// 响应头的渲染行：后台一次性转成 SharedString，渲染时只 clone Arc
    pub header_rows: Arc<[(SharedString, SharedString)]>,
}

/// Prepared view for non-streaming JSON responses matching a recognized LLM provider schema.
pub struct LlmJsonView {
    pub report: Arc<LlmReport>,
    pub answer_doc: Option<PreparedDoc>,
    pub answer_stripped_doc: Option<PreparedDoc>,
    pub has_think_tag: bool,
}

impl LlmJsonView {
    fn from_report(report: LlmReport, mut should_cancel: impl FnMut() -> bool) -> Option<Self> {
        let answer_doc = if !report.text.is_empty() {
            let doc = TextDoc::from_bytes_cancellable(
                report.text.as_bytes().to_vec(),
                &mut should_cancel,
            )?;
            Some(PreparedDoc::new(doc, false))
        } else {
            None
        };
        let (has_think_tag, answer_stripped_doc) = if report.reasoning.is_empty() {
            match llm::split_think_tags(&report.text) {
                (Some(_), stripped) => {
                    let stripped_doc = if !stripped.is_empty() {
                        let doc = TextDoc::from_bytes_cancellable(
                            stripped.as_bytes().to_vec(),
                            &mut should_cancel,
                        )?;
                        Some(PreparedDoc::new(doc, false))
                    } else {
                        None
                    };
                    (true, stripped_doc)
                }
                (None, _) => (false, None),
            }
        } else {
            (false, None)
        };
        Some(Self {
            report: Arc::new(report),
            answer_doc,
            answer_stripped_doc,
            has_think_tag,
        })
    }

    /// Returns the clean answer document according to `parse_think_tags`.
    pub fn answer_doc(&self, parse_think_tags: bool) -> Option<&PreparedDoc> {
        if parse_think_tags && self.has_think_tag {
            self.answer_stripped_doc.as_ref()
        } else {
            self.answer_doc.as_ref()
        }
    }
}

/// SSE 响应完成后的结构化视图：整份 body 在后台重放解析得到。
///
/// 不搬运在途 `SseLive` 的解析结果而是重放，是为了让"边收边看"与
/// "一次性收到"两条路径产出完全一致；代价是一次 O(n) 重解析（可取消）。
/// 唯一只有在途才知道的信息是 `first_delta`（TTFT），由 `apply_outcome`
/// 从旧 InFlight 状态里合并进来。
pub struct SseView {
    /// 事件行 `(event 名, data)`：event 未指定时为空串，渲染层自行标注。
    pub events: Arc<[(SharedString, SharedString)]>,
    /// Precomputed category per SSE event row for Events view filter chips.
    pub event_categories: Arc<[SseEventCategory]>,
    /// Precomputed index of the widest event row for horizontal list measurement.
    pub longest_event: Option<usize>,
    /// Assembled answer text document (`None` when no text delta arrived).
    pub text: Option<PreparedDoc>,
    /// Answer text document with leading `<think>...</think>` stripped (when present).
    pub text_think_stripped: Option<PreparedDoc>,
    /// True when `text` starts with a `<think>` tag and native reasoning was absent.
    pub has_think_tag: bool,
    /// Structured cross-provider LLM analysis (thinking, tool calls, usage, metadata, headers).
    pub report: Arc<LlmReport>,
    pub usage: Usage,
    /// Elapsed time to the first output delta (TTFT).
    pub first_delta: Option<Duration>,
    /// Elapsed time to the first reasoning/thinking delta.
    pub first_thinking: Option<Duration>,
    /// Elapsed time to the first answer text delta.
    pub first_answer: Option<Duration>,
}

impl SseView {
    /// Returns the clean answer document according to `parse_think_tags`.
    pub fn answer_doc(&self, parse_think_tags: bool) -> Option<&PreparedDoc> {
        if parse_think_tags && self.has_think_tag {
            self.text_think_stripped.as_ref()
        } else {
            self.text.as_ref()
        }
    }

    /// Merges live streaming timestamps captured in flight into both `SseView` and `report`.
    pub fn apply_live_timings(
        &mut self,
        first_delta: Option<Duration>,
        first_thinking: Option<Duration>,
        first_answer: Option<Duration>,
    ) {
        self.first_delta = first_delta;
        self.first_thinking = first_thinking;
        self.first_answer = first_answer;
        let report = Arc::make_mut(&mut self.report);
        report.ttft = first_delta;
        report.first_thinking = first_thinking;
        report.first_answer = first_answer;
    }

    fn prepare(
        body: &[u8],
        headers: &[(String, String)],
        total_duration: Duration,
        mut should_cancel: impl FnMut() -> bool,
    ) -> Option<SseView> {
        if should_cancel() {
            return None;
        }
        let events = sse::parse_all_cancellable(body, &mut should_cancel)?;
        let mut stream = LlmStream::new();
        for (ix, ev) in events.iter().enumerate() {
            if ix.is_multiple_of(1024) && should_cancel() {
                return None;
            }
            stream.push_delta(ev);
        }
        if should_cancel() {
            return None;
        }
        let event_count = events.len();
        let report = LlmReport::from_stream(stream, headers, event_count, total_duration);
        let usage = report.usage;
        let text = if !report.text.is_empty() {
            let doc = TextDoc::from_bytes_cancellable(
                report.text.as_bytes().to_vec(),
                &mut should_cancel,
            )?;
            Some(PreparedDoc::new(doc, false))
        } else {
            None
        };
        let (has_think_tag, text_think_stripped) = if report.reasoning.is_empty() {
            match llm::split_think_tags(&report.text) {
                (Some(_), stripped) => {
                    let stripped_doc = if !stripped.is_empty() {
                        let doc = TextDoc::from_bytes_cancellable(
                            stripped.as_bytes().to_vec(),
                            &mut should_cancel,
                        )?;
                        Some(PreparedDoc::new(doc, false))
                    } else {
                        None
                    };
                    (true, stripped_doc)
                }
                (None, _) => (false, None),
            }
        } else {
            (false, None)
        };
        let event_categories: Arc<[SseEventCategory]> = events
            .iter()
            .map(|ev| sse::classify_sse_event(ev.event.as_deref(), &ev.data))
            .collect();
        let rows: Arc<[(SharedString, SharedString)]> = events
            .into_iter()
            .map(|ev| {
                (
                    SharedString::from(ev.event.unwrap_or_default()),
                    SharedString::from(ev.data),
                )
            })
            .collect();
        let longest_event = rows
            .iter()
            .enumerate()
            .max_by_key(|(_, (_, data))| {
                data.len().min(getcat_core::body::text::MAX_LINE_CHARS * 4)
            })
            .map(|(ix, _)| ix);
        Some(SseView {
            events: rows,
            event_categories,
            longest_event,
            text,
            text_think_stripped,
            has_think_tag,
            report: Arc::new(report),
            usage,
            first_delta: None,
            first_thinking: None,
            first_answer: None,
        })
    }
}

impl ResponseView {
    /// 不可取消的同步入口；只在测试里用（生产路径一律走 `prepare_cancellable`）。
    #[cfg(test)]
    pub fn prepare(meta: ResponseMeta, body: &BodyStore) -> ResponseView {
        Self::prepare_cancellable(meta, body, || false).expect("never cancelled")
    }

    /// 在后台线程调用：所有 O(n) 工作（嗅探、美化、UTF-8 转换、建索引）都在这里完成。
    /// `should_cancel` 在每个阶段开头与美化 / 建索引的每 1 MiB 检查点被调用，返回 true 则整体放弃（None）。
    pub fn prepare_cancellable(
        meta: ResponseMeta,
        body: &BodyStore,
        mut should_cancel: impl FnMut() -> bool,
    ) -> Option<ResponseView> {
        if should_cancel() {
            return None;
        }
        let head = body.head(SNIFF_LEN);
        let mut kind = detect(meta.content_type.as_deref(), head);
        let image_format = detect_image_format(meta.content_type.as_deref(), head);
        let header_rows: Arc<[(SharedString, SharedString)]> = meta
            .headers
            .iter()
            .map(|(k, v)| (SharedString::from(k.clone()), SharedString::from(v.clone())))
            .collect();
        if !kind.is_text() {
            let image = image_format.and_then(|fmt| {
                let bytes = body.memory()?;
                ImageView::prepare(fmt, bytes)
            });
            return Some(ResponseView {
                meta,
                kind,
                raw: None,
                pretty: None,
                can_pretty: false,
                pretty_dehydrated: false,
                image,
                media_mode: MediaViewMode::Preview,
                json_table: None,
                can_json_table: false,
                json_mode: JsonBodyMode::Text,
                sse: None,
                llm_json: None,
                header_rows,
            });
        }
        match body.memory_bytes() {
            Some(bytes) => {
                let is_sse = sse::is_sse(meta.content_type.as_deref());
                // When detect() promoted a > SNIFF_LEN response from a non-JSON Content-Type
                // based on its 8 KiB prefix, verify the full in-memory body is valid JSON so a
                // JSON prefix followed by trailing markup/text reverts to the header's kind.
                let header_only_kind = meta.content_type.as_deref().map(|ct| detect(Some(ct), b""));
                if kind == ContentKind::Json
                    && !is_sse
                    && header_only_kind.is_some_and(|hk| hk != ContentKind::Json)
                    && bytes.len() >= SNIFF_LEN
                    && bytes.len() <= PRETTY_AUTO_MAX_BYTES
                {
                    let candidate = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
                    if !getcat_core::body::pretty::is_valid_json(candidate) {
                        kind = header_only_kind.unwrap_or(ContentKind::Text);
                    }
                }
                let is_json = kind == ContentKind::Json && !is_sse;
                let is_markup = matches!(kind, ContentKind::Xml | ContentKind::Html) && !is_sse;
                let image = image_format
                    .filter(|fmt| fmt.is_svg())
                    .and_then(|fmt| ImageView::prepare(fmt, &bytes));
                let sse = if is_sse {
                    Some(SseView::prepare(
                        &bytes,
                        &meta.headers,
                        meta.duration,
                        &mut should_cancel,
                    )?)
                } else {
                    None
                };
                if is_json {
                    if bytes.len() <= PRETTY_AUTO_MAX_BYTES {
                        let pretty_doc = pretty_json_to_text_doc_with(&bytes, &mut should_cancel)?;
                        let json_bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
                        let can_json_table = JsonTable::may_be_table(json_bytes);
                        let llm_json = match llm::inspect_json_response(
                            json_bytes,
                            &meta.headers,
                            meta.duration,
                        ) {
                            Some(report) => {
                                Some(LlmJsonView::from_report(report, &mut should_cancel)?)
                            }
                            None => None,
                        };
                        // Defer building `raw` (and its LineIndex) until Raw view is requested,
                        // and defer `JsonTable` extraction until the user opens Table mode.
                        Some(ResponseView {
                            meta,
                            kind,
                            raw: None,
                            pretty: Some(PreparedDoc::new(pretty_doc, false)),
                            can_pretty: true,
                            pretty_dehydrated: false,
                            image: None,
                            media_mode: MediaViewMode::Preview,
                            json_table: None,
                            can_json_table,
                            json_mode: JsonBodyMode::Text,
                            sse: None,
                            llm_json,
                            header_rows,
                        })
                    } else {
                        // Above PRETTY_AUTO_MAX_BYTES: skip eager pretty-printing so huge JSON
                        // opens immediately in zero-copy Virtual Raw; user can format on demand.
                        let raw_doc = TextDoc::from_shared_bytes_with(bytes, &mut should_cancel)?;
                        Some(ResponseView {
                            meta,
                            kind,
                            raw: Some(PreparedDoc::new(raw_doc, false)),
                            pretty: None,
                            can_pretty: true,
                            pretty_dehydrated: false,
                            image: None,
                            media_mode: MediaViewMode::Preview,
                            json_table: None,
                            can_json_table: false,
                            json_mode: JsonBodyMode::Text,
                            sse: None,
                            llm_json: None,
                            header_rows,
                        })
                    }
                } else if is_markup {
                    if bytes.len() <= PRETTY_AUTO_MAX_BYTES {
                        let pretty_doc = pretty_xml_to_text_doc_with(&bytes, &mut should_cancel)?;
                        // Defer building `raw` until Raw view is requested; `can_pretty` is true
                        // so large XML/HTML tabs re-hydrate via the kind-aware async formatter.
                        Some(ResponseView {
                            meta,
                            kind,
                            raw: None,
                            pretty: Some(PreparedDoc::new(pretty_doc, false)),
                            can_pretty: true,
                            pretty_dehydrated: false,
                            image,
                            media_mode: MediaViewMode::Preview,
                            json_table: None,
                            can_json_table: false,
                            json_mode: JsonBodyMode::Text,
                            sse: None,
                            llm_json: None,
                            header_rows,
                        })
                    } else {
                        let raw_doc = TextDoc::from_shared_bytes_with(bytes, &mut should_cancel)?;
                        Some(ResponseView {
                            meta,
                            kind,
                            raw: Some(PreparedDoc::new(raw_doc, false)),
                            pretty: None,
                            can_pretty: true,
                            pretty_dehydrated: false,
                            image,
                            media_mode: MediaViewMode::Preview,
                            json_table: None,
                            can_json_table: false,
                            json_mode: JsonBodyMode::Text,
                            sse: None,
                            llm_json: None,
                            header_rows,
                        })
                    }
                } else {
                    let raw_doc = TextDoc::from_shared_bytes_with(bytes, &mut should_cancel)?;
                    Some(ResponseView {
                        meta,
                        kind,
                        raw: Some(PreparedDoc::new(raw_doc, false)),
                        pretty: None,
                        can_pretty: false,
                        pretty_dehydrated: false,
                        image,
                        media_mode: MediaViewMode::Preview,
                        json_table: None,
                        can_json_table: false,
                        json_mode: JsonBodyMode::Text,
                        sse,
                        llm_json: None,
                        header_rows,
                    })
                }
            }
            None => {
                // 落盘：不美化，只对前 HEAD_BYTES 建索引（C 档）；切口可能落在一个多字节字符中间，先裁掉残缺的尾巴
                let head = trim_partial_utf8(body.head(HEAD_BYTES)).to_vec();
                let raw = PreparedDoc::new(
                    TextDoc::from_bytes_cancellable(head, &mut should_cancel)?,
                    true,
                );
                Some(ResponseView {
                    meta,
                    kind,
                    raw: Some(raw),
                    pretty: None,
                    can_pretty: false,
                    pretty_dehydrated: false,
                    image: None,
                    media_mode: MediaViewMode::Preview,
                    json_table: None,
                    can_json_table: false,
                    json_mode: JsonBodyMode::Text,
                    sse: None,
                    llm_json: None,
                    header_rows,
                })
            }
        }
    }

    /// 当前应显示的文档：要 Pretty 且有 Pretty 时给 Pretty，否则给 Raw；二进制为 None。
    pub fn doc(&self, pretty: bool) -> Option<&PreparedDoc> {
        if pretty {
            self.pretty.as_ref().or(self.raw.as_ref())
        } else {
            self.raw.as_ref().or(self.pretty.as_ref())
        }
    }

    pub fn has_pretty(&self) -> bool {
        self.pretty.is_some() || self.can_pretty
    }

    pub fn has_json_table(&self) -> bool {
        self.json_table.is_some() || self.can_json_table
    }

    /// Synchronously materializes `json_table` from `body` for small JSON payloads. If full
    /// parsing determines the JSON is not a uniform object array, disables `can_json_table` and
    /// reverts `json_mode` to `Text`.
    pub fn ensure_json_table(&mut self, body: &BodyStore) -> Option<&JsonTable> {
        if self.json_table.is_none() && self.can_json_table {
            let extracted = body
                .memory()
                .and_then(|bytes| JsonTable::extract_cancellable(bytes, || false).flatten());
            match extracted {
                Some(table) => self.json_table = Some(table),
                None => {
                    self.can_json_table = false;
                    self.json_mode = JsonBodyMode::Text;
                }
            }
        }
        self.json_table.as_ref()
    }

    /// Lazily materializes `raw` zero-copy from `body.memory_bytes()` when deferred for JSON.
    pub fn ensure_raw(&mut self, body: &BodyStore) -> Option<&PreparedDoc> {
        if self.raw.is_none()
            && self.kind.is_text()
            && let Some(bytes) = body.memory_bytes()
        {
            self.raw = Some(PreparedDoc::new(TextDoc::from_shared_bytes(bytes), false));
        }
        self.raw.as_ref()
    }

    /// Installs an on-demand background pretty-printed document.
    pub fn set_pretty_doc(&mut self, doc: TextDoc) {
        self.pretty = Some(PreparedDoc::new(doc, false));
        self.pretty_dehydrated = false;
    }

    /// Releases formatted docs, `JsonTable` cells, and `SharedString` caches while keeping
    /// `BodyStore` intact so reactivating the tab can re-hydrate on demand.
    pub fn dehydrate(&mut self) {
        if self.pretty.take().is_some() {
            self.pretty_dehydrated = true;
        }
        self.json_table = None;
        if let Some(raw) = &mut self.raw {
            raw.clear_shared_cache();
        }
        if let Some(sse) = &mut self.sse {
            if let Some(text) = &mut sse.text {
                text.clear_shared_cache();
            }
            if let Some(stripped) = &mut sse.text_think_stripped {
                stripped.clear_shared_cache();
            }
        }
        if let Some(llm_json) = &mut self.llm_json {
            if let Some(doc) = &mut llm_json.answer_doc {
                doc.clear_shared_cache();
            }
            if let Some(doc) = &mut llm_json.answer_stripped_doc {
                doc.clear_shared_cache();
            }
        }
    }

    /// Re-materializes any dehydrated `pretty` document synchronously for payloads up to
    /// [`PRETTY_SYNC_REHYDRATE_MAX_BYTES`]. Returns `true` when the caller should spawn an async
    /// background pretty-print task instead (JSON, XML, or HTML larger than the sync threshold).
    pub fn rehydrate(&mut self, body: &BodyStore) -> bool {
        if self.pretty_dehydrated && self.pretty.is_none() {
            if let Some(bytes) = body.memory() {
                if bytes.len() <= PRETTY_SYNC_REHYDRATE_MAX_BYTES {
                    let doc = if matches!(self.kind, ContentKind::Xml | ContentKind::Html) {
                        pretty_xml_to_text_doc(bytes)
                    } else {
                        pretty_json_to_text_doc(bytes)
                    };
                    self.pretty = Some(PreparedDoc::new(doc, false));
                    self.pretty_dehydrated = false;
                    return false;
                }
                self.pretty_dehydrated = false;
                return true;
            }
            self.pretty_dehydrated = false;
        }
        false
    }

    /// Drops heavy document buffers immediately when a tab is closed (`on_removed`).
    pub fn clear_docs_for_removal(&mut self) {
        self.raw = None;
        self.pretty = None;
        self.can_pretty = false;
        self.pretty_dehydrated = false;
        self.image = None;
        self.json_table = None;
        self.can_json_table = false;
        self.sse = None;
        self.llm_json = None;
    }

    /// 落盘响应：raw 只是前 HEAD_BYTES 的预览。`response_pane.rs` 据此决定是否显示
    /// "查看完整响应"的入口提示。
    pub fn is_preview(&self) -> bool {
        matches!(
            self.raw,
            Some(PreparedDoc {
                tier: ViewTier::Preview,
                ..
            })
        )
    }
}

/// 后台准备失败时的用户可见前缀（完整文案 `Background processing failed: <panic 信息>`；
/// 它是 `RequestError::Other` 的载荷，界面上按技术细节原样显示）。
pub(crate) const PREPARE_PANIC_PREFIX: &str = "Background processing failed";

/// 后台准备完成、等 `apply_outcome` 写回的一份结果：原始存储、渲染视图、后置操作报告
/// （没有启用的后置操作时为 None）。
pub(crate) type Prepared = (BodyStore, ResponseView, Option<PostReport>);

/// Post-response script context passed to the background preparation thread.
#[derive(Clone, Default)]
pub(crate) struct PostScriptContext {
    pub units: Vec<ScriptUnit>,
    pub sets: VariableSets,
    pub chain: Vec<Ulid>,
    pub env_id: Option<Ulid>,
    pub cancel: Option<Arc<AtomicBool>>,
}

/// 后台线程的总入口：`catch_unwind` 包住全部 O(n) 工作（spec §11：后台 panic 不得传播到主线程）。
/// - `None`：已取消，调用方什么都不回写；
/// - `Some(Err(Other("后台处理异常：…")))`：准备阶段 panic，Tab 显示为失败而不是永远停在"发送中"。
#[cfg(test)]
pub(crate) fn prepare_guarded(
    meta: ResponseMeta,
    body: BodyStore,
    post_ops: Vec<PostOp>,
    should_cancel: impl FnMut() -> bool,
) -> Option<Result<Prepared, RequestError>> {
    prepare_guarded_with(meta, body, post_ops, None, ops::run_post_ops, should_cancel)
}

pub(crate) fn prepare_guarded_with_scripts(
    meta: ResponseMeta,
    body: BodyStore,
    post_ops: Vec<PostOp>,
    post_scripts: Option<PostScriptContext>,
    should_cancel: impl FnMut() -> bool,
) -> Option<Result<Prepared, RequestError>> {
    prepare_guarded_with(
        meta,
        body,
        post_ops,
        post_scripts,
        ops::run_post_ops,
        should_cancel,
    )
}

/// [`prepare_guarded_with_scripts`] 的实现；`run_post` 是后置操作执行器（生产固定为 `ops::run_post_ops`，
/// 抽成参数是为了让测试能注入一个会 panic 的执行器）。
fn prepare_guarded_with(
    meta: ResponseMeta,
    body: BodyStore,
    post_ops: Vec<PostOp>,
    post_scripts: Option<PostScriptContext>,
    run_post: impl FnOnce(&[PostOp], &ResponseMeta, Option<&[u8]>) -> PostReport,
    should_cancel: impl FnMut() -> bool,
) -> Option<Result<Prepared, RequestError>> {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        // 后置操作先跑：它要读 meta，而 prepare_cancellable 会把 meta 移进视图。
        // 只看启用的：全部停用时与没有操作一样给 None，「操作」页签不出现（同前置操作）
        let has_ops = post_ops.iter().any(|o| o.enabled);
        let has_scripts = post_scripts.as_ref().is_some_and(|s| !s.units.is_empty());
        let report = if has_ops || has_scripts {
            // 单独再包一层：后置操作 panic 只丢掉操作报告，响应视图照常准备
            match catch_unwind(AssertUnwindSafe(|| {
                let mut report = if has_ops {
                    run_post(&post_ops, &meta, body.memory())
                } else {
                    PostReport::default()
                };
                if let Some(ps) = post_scripts
                    && !ps.units.is_empty()
                {
                    let sr = script::run_post_scripts(
                        &ps.units,
                        &meta,
                        body.memory(),
                        &ps.sets,
                        &ps.chain,
                        ps.env_id,
                        &[],
                        ps.cancel,
                    );
                    report.script_outcomes = sr.outcomes;
                    report.script_mutations = sr.mutations;
                }
                report
            })) {
                Ok(report) if report.has_content() => Some(report),
                Ok(_) => None,
                Err(payload) => {
                    let message = panic_message(payload.as_ref());
                    tracing::error!("post-ops panicked: {message}");
                    None
                }
            }
        } else {
            None
        };
        ResponseView::prepare_cancellable(meta, &body, should_cancel).map(|view| (view, report))
    }));
    match outcome {
        Ok(Some((view, report))) => Some(Ok((body, view, report))),
        Ok(None) => None,
        Err(payload) => {
            let message = panic_message(payload.as_ref());
            tracing::error!("response preparation panicked: {message}");
            Some(Err(RequestError::Other(format!(
                "{PREPARE_PANIC_PREFIX}: {message}"
            ))))
        }
    }
}

/// `panic!` 的载荷通常是 `&str` 或 `String`；其它类型给一个固定文案。
fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// 后台准备阶段的取消旗标：随 `InFlight` 一起被 drop（取消、重发、关 Tab）时自动置位，
/// 正在运行的美化 / 建索引会在下一个 1 MiB 检查点退出。
#[derive(Debug)]
pub struct CancelFlag(Arc<AtomicBool>);

impl CancelFlag {
    pub fn new() -> CancelFlag {
        CancelFlag(Arc::new(AtomicBool::new(false)))
    }

    pub fn handle(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
}

impl Default for CancelFlag {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for CancelFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// SSE 在途的实时状态：每个 `StreamEvent::Chunk` 到达时增量解析、拼装、记时。
///
/// 这是"收到就展示"的数据源——渲染层在 InFlight 期间直接读它。
/// 解析工作在主线程完成：SSE 分片小（一个大模型 token 几十字节），
/// 单块解析是 O(chunk) 的，远低于一帧的预算。
#[derive(Default)]
pub struct SseLive {
    parser: SseParser,
    /// Delta assembly and usage collection (`stream.text` is live answer text).
    pub stream: LlmStream,
    /// Number of dispatched SSE/NDJSON events (shown in the live status bar).
    pub event_count: usize,
    /// Elapsed time to the first output delta (TTFT); merged into `SseView` on completion.
    pub first_delta: Option<Duration>,
    /// Elapsed time to the first reasoning/thinking delta.
    pub first_thinking: Option<Duration>,
    /// Elapsed time to the first answer text delta.
    pub first_answer: Option<Duration>,
    /// When true (e.g. default display mode is `Raw`), retains raw wire bytes up to
    /// [`LIVE_CAP_BYTES`] even after LLM text deltas arrive.
    keep_raw: bool,
    /// Total bytes fed into [`Self::push`] to enforce [`LIVE_CAP_BYTES`] even after `raw` is
    /// discarded once delta text arrives.
    received_bytes: usize,
    /// Raw bytes retained either as fallback before LLM deltas arrive or when `keep_raw` is set.
    raw: Vec<u8>,
    /// Cached display snapshot invalidated only when new chunks arrive in [`Self::push`].
    cached_display: RefCell<Option<SharedString>>,
    /// Cached raw UTF-8 snapshot invalidated when new chunks arrive in [`Self::push`].
    cached_raw: RefCell<Option<SharedString>>,
}

/// 在途累积的字节上限。正常大模型流远小于此；这是对"错标成 text/event-stream
/// 的超大响应"的保险——body 侧超过 64 MiB 会落盘，而 live 侧全在内存，必须自己设界。
/// 到顶后停止解析与累积，完成后照常走 Done 的完整视图 / 落盘预览路径。
pub(crate) const LIVE_CAP_BYTES: usize = 8 * 1024 * 1024;

impl SseLive {
    /// Creates an in-flight SSE collector optionally preserving raw wire bytes for live Raw view.
    pub fn with_keep_raw(keep_raw: bool) -> Self {
        Self {
            keep_raw,
            ..Self::default()
        }
    }

    /// Enables retaining subsequent raw wire bytes if the user switches to Raw mid-stream.
    pub fn enable_keep_raw(&mut self) {
        self.keep_raw = true;
    }

    /// Feeds one response chunk; `elapsed` is the elapsed time since the request started.
    pub fn push(&mut self, chunk: &[u8], elapsed: Duration) {
        if self.received_bytes >= LIVE_CAP_BYTES {
            return;
        }
        self.received_bytes = self.received_bytes.saturating_add(chunk.len());
        self.cached_display.get_mut().take();
        self.cached_raw.get_mut().take();
        if self.keep_raw || !self.stream.has_text() {
            self.raw.extend_from_slice(chunk);
        }
        for ev in self.parser.push(chunk) {
            self.event_count += 1;
            let delta = self.stream.push_delta(&ev);
            if delta.any_output() && self.first_delta.is_none() {
                self.first_delta = Some(elapsed);
            }
            if delta.has_reasoning && self.first_thinking.is_none() {
                self.first_thinking = Some(elapsed);
            }
            if delta.has_text && self.first_answer.is_none() {
                self.first_answer = Some(elapsed);
            }
        }
        if !self.keep_raw && self.stream.has_text() && !self.raw.is_empty() {
            self.raw.clear();
            self.raw.shrink_to_fit();
        }
    }

    #[cfg(test)]
    pub(crate) fn raw_len(&self) -> usize {
        self.raw.len()
    }

    /// Returns assembled live text when available, otherwise falls back to raw wire text.
    pub fn display_text(&self) -> SharedString {
        if let Some(cached) = self.cached_display.borrow().as_ref() {
            return cached.clone();
        }
        let text = if self.stream.has_text() {
            SharedString::from(self.stream.text.clone())
        } else {
            SharedString::from(String::from_utf8_lossy(trim_partial_utf8(&self.raw)).into_owned())
        };
        *self.cached_display.borrow_mut() = Some(text.clone());
        text
    }

    /// Returns raw wire stream bytes decoded lossily (trimming any incomplete trailing UTF-8).
    pub fn raw_text(&self) -> SharedString {
        if let Some(cached) = self.cached_raw.borrow().as_ref() {
            return cached.clone();
        }
        let text =
            SharedString::from(String::from_utf8_lossy(trim_partial_utf8(&self.raw)).into_owned());
        *self.cached_raw.borrow_mut() = Some(text.clone());
        text
    }
}

/// 一次发送的前置 + 后置操作与脚本结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpsReport {
    pub pre: Vec<(PreOp, OpOutcome)>,
    pub pre_scripts: Vec<ScriptRunOutcome>,
    pub post: PostReport,
}

impl OpsReport {
    pub fn total(&self) -> usize {
        self.pre.len()
            + self
                .pre_scripts
                .iter()
                .filter(|s| s.error.is_some())
                .count()
            + self.post.total()
    }

    pub fn passed(&self) -> usize {
        self.pre
            .iter()
            .filter(|(_, o)| *o == OpOutcome::Passed)
            .count()
            + self.post.passed()
    }

    pub fn failed(&self) -> usize {
        self.pre
            .iter()
            .filter(|(_, o)| matches!(o, OpOutcome::Failed(_)))
            .count()
            + self
                .pre_scripts
                .iter()
                .filter(|s| s.error.is_some())
                .count()
            + self
                .post
                .results
                .iter()
                .filter(|(_, o)| matches!(o, OpOutcome::Failed(_)))
                .count()
            + self
                .post
                .script_outcomes
                .iter()
                .map(|s| {
                    s.tests.iter().filter(|t| !t.passed).count() + usize::from(s.error.is_some())
                })
                .sum::<usize>()
    }

    /// Counts ops skipped due to missing variable scopes (`NoActiveEnvironment` / `NoFolder`),
    /// excluding `RequestFailed` skips so transport errors aren't echoed as op warnings.
    pub fn skipped_scope(&self) -> usize {
        let is_scope_skip = |o: &OpOutcome| {
            matches!(
                o,
                OpOutcome::Skipped(ops::OpSkip::NoActiveEnvironment | ops::OpSkip::NoFolder)
            )
        };
        self.pre.iter().filter(|(_, o)| is_scope_skip(o)).count()
            + self
                .post
                .results
                .iter()
                .filter(|(_, o)| is_scope_skip(o))
                .count()
    }

    pub fn has_content(&self) -> bool {
        !self.pre.is_empty() || !self.pre_scripts.is_empty() || self.post.has_content()
    }
}

pub enum ResponseState {
    Idle,
    InFlight {
        /// 请求发起时刻；状态行每 TICK_INTERVAL 重绘一次以显示实时耗时。
        started: Instant,
        received: u64,
        total: Option<u64>,
        /// SSE 响应的实时解析状态；`Head` 事件确认是 SSE 后建立。
        live: Option<SseLive>,
        /// Isolated child entity rendering live SSE text incrementally via `TextViewState::push_str`.
        live_view: Option<Entity<SseLiveView>>,
        /// 实时时间轴（每完成一个阶段更新一次）。
        timeline: Option<Box<Timeline>>,
        /// 持有进度任务、计时任务与完成任务；状态被替换即 drop → 底层 tokio 任务 abort。
        _tasks: Vec<Task<()>>,
        /// 随状态一起 drop → 后台准备阶段在下一个检查点退出。
        _cancel: CancelFlag,
    },
    Done {
        /// 保留原始存储：`save_body` / `open_body_with_system` 需要它读回完整字节，
        /// 且 `Spilled` 的临时文件守卫必须随 Done 状态一起存活，否则文件会被 drop 删除。
        body: BodyStore,
        view: ResponseView,
        /// 这次发送的前后置操作结果；两边都没有启用的操作时为 None，「操作」页签随之不出现。
        ops: Option<Box<OpsReport>>,
    },
    Failed {
        error: RequestError,
        /// 失败前最后一份时间轴：标出停在哪个阶段。取消时为 None。
        timeline: Option<Box<Timeline>>,
        /// 请求失败（网络错误、后台处理异常）时仍保留的前置结果，后置操作逐条记为
        /// `Skipped(RequestFailed)`；两边都没有启用的操作、或是用户取消时为 None。
        ops: Option<Box<OpsReport>>,
    },
}

impl ResponseState {
    pub fn is_in_flight(&self) -> bool {
        matches!(self, ResponseState::InFlight { .. })
    }

    /// 当前可展示的时间轴：进行中是实时快照，完成后在响应上，失败时是最后一份。
    pub fn timeline(&self) -> Option<&Timeline> {
        match self {
            ResponseState::Idle => None,
            ResponseState::InFlight { timeline, .. } | ResponseState::Failed { timeline, .. } => {
                timeline.as_deref()
            }
            ResponseState::Done { view, .. } => view.meta.timeline.as_deref(),
        }
    }

    #[cfg(test)]
    pub fn is_done(&self) -> bool {
        matches!(self, ResponseState::Done { .. })
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&RequestError> {
        match self {
            ResponseState::Failed { error, .. } => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use getcat_core::body::spill::SpillFile;
    use getcat_core::body::tier::{EDITOR_MAX_BYTES, EDITOR_MAX_LINES};
    use getcat_core::model::{AssertOp, PostOpKind, ResponseSource};
    use std::time::Duration;

    fn meta(ct: Option<&str>, len: u64) -> ResponseMeta {
        ResponseMeta {
            status: 200,
            status_text: "OK".into(),
            headers: vec![("x-a".into(), "1".into()), ("x-b".into(), "2".into())],
            duration: Duration::from_millis(1),
            ttfb: None,
            body_len: len,
            content_type: ct.map(str::to_string),
            http_version: None,
            certificate: None,
            ..Default::default()
        }
    }

    fn mem(body: &[u8]) -> BodyStore {
        BodyStore::in_memory(body.to_vec())
    }

    fn prepare(ct: Option<&str>, body: &[u8]) -> ResponseView {
        ResponseView::prepare(meta(ct, body.len() as u64), &mem(body))
    }

    #[test]
    fn small_json_gets_editor_tier_with_pretty_and_lazy_zero_copy_raw() {
        let body = mem(br#"{"a":1}"#);
        let mut v = ResponseView::prepare(meta(Some("application/json"), 7), &body);
        assert_eq!(v.kind, ContentKind::Json);
        // Raw is deferred until requested when Pretty is eagerly built.
        assert!(v.raw.is_none());
        let pretty = v.pretty.as_ref().unwrap();
        assert_eq!(pretty.tier, ViewTier::Editor);
        assert_eq!(pretty.doc.text(), "{\n  \"a\": 1\n}");
        assert_eq!(pretty.doc.line_count(), 3);
        assert!(v.has_pretty());
        assert!(!v.is_preview());
        assert_eq!(v.doc(true).unwrap().doc.text(), pretty.doc.text());

        let raw = v.ensure_raw(&body).unwrap();
        assert_eq!(raw.tier, ViewTier::Editor);
        assert_eq!(raw.doc.text(), r#"{"a":1}"#);
        assert!(
            raw.doc.is_shared_bytes(),
            "raw TextDoc must share BodyStore Bytes zero-copy"
        );
        assert_eq!(v.doc(false).unwrap().doc.text(), r#"{"a":1}"#);
    }

    #[test]
    fn json_above_pretty_auto_max_bytes_skips_eager_pretty_and_uses_zero_copy_raw() {
        let mut buf = Vec::with_capacity(PRETTY_AUTO_MAX_BYTES + 64);
        buf.extend_from_slice(br#"{"data":""#);
        buf.resize(PRETTY_AUTO_MAX_BYTES + 16, b'a');
        buf.extend_from_slice(br#""}"#);
        let body = BodyStore::in_memory(buf);
        let v = ResponseView::prepare(meta(Some("application/json"), body.len()), &body);
        assert_eq!(v.kind, ContentKind::Json);
        assert!(
            v.pretty.is_none(),
            "JSON > PRETTY_AUTO_MAX_BYTES must skip eager pretty-printing"
        );
        assert!(
            v.has_pretty(),
            "toggle stays available for on-demand pretty-printing"
        );
        let raw = v.raw.as_ref().expect("raw is built immediately");
        assert_eq!(raw.tier, ViewTier::Virtual);
        assert!(
            raw.doc.is_shared_bytes(),
            "large raw TextDoc must share BodyStore Bytes zero-copy"
        );
    }

    #[test]
    fn text_has_no_pretty_and_doc_falls_back_to_raw() {
        let v = prepare(Some("text/plain"), b"hi");
        assert!(v.pretty.is_none());
        assert!(!v.has_pretty());
        assert_eq!(v.doc(true).unwrap().doc.text(), "hi");
    }

    #[test]
    fn oversized_text_switches_to_virtual_tier() {
        let big = vec![b'x'; EDITOR_MAX_BYTES + 1];
        let v = prepare(Some("text/plain"), &big);
        assert_eq!(v.raw.as_ref().unwrap().tier, ViewTier::Virtual);
        assert_eq!(v.raw.as_ref().unwrap().doc.line_count(), 1);
    }

    #[test]
    fn too_many_lines_switch_to_virtual_tier() {
        let many = "a\n".repeat(EDITOR_MAX_LINES + 1);
        let v = prepare(Some("text/plain"), many.as_bytes());
        assert_eq!(v.raw.as_ref().unwrap().tier, ViewTier::Virtual);
        assert_eq!(
            v.raw.as_ref().unwrap().doc.line_count(),
            EDITOR_MAX_LINES + 1
        );
    }

    #[test]
    fn pretty_and_raw_choose_tiers_independently() {
        // 紧凑 JSON 一行 500 KB → raw 是 A 档；美化后 25 万行 → pretty 是 B 档
        let compact = format!("[{}1]", "1,".repeat(250_000));
        let body = mem(compact.as_bytes());
        let mut v = ResponseView::prepare(meta(Some("application/json"), body.len()), &body);
        assert_eq!(v.pretty.as_ref().unwrap().tier, ViewTier::Virtual);
        assert_eq!(v.ensure_raw(&body).unwrap().tier, ViewTier::Editor);
    }

    #[test]
    fn spilled_body_is_preview_of_head_only() {
        let (guard, _file) = SpillFile::create().unwrap();
        let body = BodyStore::Spilled {
            file: Arc::new(guard),
            len: 100 * 1024 * 1024,
            head: Arc::from(&br#"{"a":1}"#[..]),
        };
        let v = ResponseView::prepare(meta(Some("application/json"), 100 * 1024 * 1024), &body);
        assert!(v.is_preview());
        assert!(
            v.pretty.is_none(),
            "spilled bodies are never pretty-printed"
        );
        let raw = v.raw.as_ref().unwrap();
        assert_eq!(raw.tier, ViewTier::Preview);
        assert_eq!(raw.doc.text(), r#"{"a":1}"#);
    }

    #[test]
    fn binary_body_has_no_docs() {
        let v = prepare(Some("image/png"), b"\x89PNG\0");
        assert_eq!(v.kind, ContentKind::Binary);
        assert!(v.raw.is_none() && v.pretty.is_none());
        assert!(v.doc(true).is_none());
    }

    #[test]
    fn header_rows_are_prepared_once() {
        let v = prepare(None, b"x");
        assert_eq!(v.header_rows.len(), 2);
        assert_eq!(v.header_rows[0].0.as_ref(), "x-a");
        assert_eq!(v.header_rows[1].1.as_ref(), "2");
    }

    #[test]
    fn cancellation_aborts_preparation() {
        let body = mem(br#"{"a":1}"#);
        assert!(
            ResponseView::prepare_cancellable(meta(Some("application/json"), 7), &body, || true)
                .is_none()
        );
    }

    #[test]
    fn cancel_flag_is_raised_on_drop() {
        let flag = CancelFlag::new();
        let handle = flag.handle();
        assert!(!handle.load(Ordering::Relaxed));
        drop(flag);
        assert!(handle.load(Ordering::Relaxed));
    }

    #[test]
    fn spilled_head_is_trimmed_at_a_utf8_boundary() {
        let (guard, _file) = SpillFile::create().unwrap();
        let full = "名名".as_bytes();
        let body = BodyStore::Spilled {
            file: Arc::new(guard),
            len: 100 * 1024 * 1024,
            // head 的切口落在第二个字中间
            head: Arc::from(&full[..full.len() - 1]),
        };
        let v = ResponseView::prepare(meta(Some("text/plain"), 100 * 1024 * 1024), &body);
        assert_eq!(v.raw.as_ref().unwrap().doc.text(), "名");
    }

    #[test]
    fn sse_response_gets_event_view_with_text_and_usage() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n",
        );
        let v = prepare(Some("text/event-stream; charset=utf-8"), body.as_bytes());
        assert_eq!(v.kind, ContentKind::Text);
        let sse = v.sse.as_ref().expect("SSE 响应必须有事件视图");
        assert_eq!(sse.events.len(), 4);
        let text = sse.text.as_ref().expect("拼装文本");
        assert_eq!(text.doc.text(), "Hello");
        assert_eq!(sse.usage.input_tokens, Some(3));
        assert_eq!(sse.usage.output_tokens, Some(2));
        // TTFT 是时序事实，重放解析不出来，由 apply_outcome 合并
        assert_eq!(sse.first_delta, None);
        // 原始视图照常存在，事件视图是额外的
        assert!(v.raw.is_some());
    }

    #[test]
    fn sse_without_recognizable_deltas_has_events_but_no_text() {
        let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"result\":{}}\n\n";
        let v = prepare(Some("text/event-stream"), body.as_bytes());
        let sse = v.sse.as_ref().unwrap();
        assert_eq!(sse.events.len(), 1);
        assert_eq!(sse.events[0].0.as_ref(), "message");
        assert!(sse.text.is_none());
        assert!(sse.usage.is_empty());
    }

    #[test]
    fn non_sse_text_has_no_sse_view() {
        let v = prepare(Some("application/json"), br#"{"a":1}"#);
        assert!(v.sse.is_none());
    }

    #[test]
    fn sse_live_assembles_incrementally_and_records_first_delta() {
        let mut live = SseLive::default();
        // 第一块只有半个事件：还拼不出任何东西
        live.push(
            b"data: {\"choices\":[{\"delta\":{\"cont",
            Duration::from_millis(10),
        );
        assert_eq!(live.event_count, 0);
        assert_eq!(live.first_delta, None);
        // 补齐后事件派发、文本出现、TTFT 定格在本块的时刻
        live.push(
            b"ent\":\"Hi\"}}]}\n\ndata: [DONE]\n\n",
            Duration::from_millis(30),
        );
        assert_eq!(live.event_count, 2);
        assert_eq!(live.first_delta, Some(Duration::from_millis(30)));
        assert_eq!(live.display_text().as_ref(), "Hi");
        assert_eq!(
            live.raw_len(),
            0,
            "raw fallback buffer must be cleared once delta text arrives"
        );
        live.push(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"!\"}}]}\n\n",
            Duration::from_millis(40),
        );
        assert_eq!(live.display_text().as_ref(), "Hi!");
        assert_eq!(
            live.raw_len(),
            0,
            "raw fallback buffer must stay empty on subsequent delta chunks"
        );
    }

    #[test]
    fn sse_live_stops_accumulating_at_the_cap() {
        let mut live = SseLive::default();
        // 一块直接越过上限：允许略超（按块判断），但之后不再增长
        live.push(&vec![b'x'; LIVE_CAP_BYTES + 1], Duration::from_millis(1));
        let len = live.display_text().len();
        live.push(b"data: more\n\n", Duration::from_millis(2));
        assert_eq!(live.display_text().len(), len, "到顶后不再累积");
        assert_eq!(live.event_count, 0, "到顶后不再解析事件");
    }

    #[test]
    fn sse_live_falls_back_to_raw_text_when_no_delta() {
        let mut live = SseLive::default();
        live.push("data: 你好\n\n".as_bytes(), Duration::from_millis(5));
        assert_eq!(live.event_count, 1);
        assert!(live.first_delta.is_none());
        // 拼不出 delta：原样展示已收到的流
        assert_eq!(live.display_text().as_ref(), "data: 你好\n\n");
        // 跨界的多字节字符不会以乱码出现
        let mut partial = SseLive::default();
        let bytes = "data: 名".as_bytes();
        partial.push(&bytes[..bytes.len() - 1], Duration::from_millis(1));
        assert_eq!(partial.display_text().as_ref(), "data: ");
    }

    #[test]
    fn prepare_guarded_turns_a_panic_into_failed() {
        let body = mem(br#"{"a":1}"#);
        let result = prepare_guarded(meta(Some("application/json"), 7), body, Vec::new(), || {
            panic!("boom in background")
        });
        match result {
            Some(Err(RequestError::Other(msg))) => {
                assert!(msg.starts_with(PREPARE_PANIC_PREFIX), "{msg}");
                assert!(msg.contains("boom in background"), "{msg}");
            }
            other => panic!(
                "expected Some(Err(Other)), got {:?}",
                other.map(|r| r.map(|_| ()))
            ),
        }
        // 正常路径与取消路径不受影响
        assert!(matches!(
            prepare_guarded(
                meta(Some("application/json"), 7),
                mem(br#"{"a":1}"#),
                Vec::new(),
                || false
            ),
            Some(Ok(_))
        ));
        assert!(prepare_guarded(meta(None, 2), mem(b"{}"), Vec::new(), || true).is_none());
    }

    /// 后置操作与视图在同一次后台准备里完成；全部停用时与没有操作一样不出报告。
    #[test]
    fn prepare_guarded_runs_only_enabled_post_ops() {
        let status_is = |enabled: bool, expected: &str| PostOp {
            enabled,
            kind: PostOpKind::Assert {
                subject: ResponseSource::Status,
                op: AssertOp::Equals,
                expected: expected.into(),
            },
        };
        let report = |post_ops: Vec<PostOp>| match prepare_guarded(
            meta(Some("application/json"), 2),
            mem(b"{}"),
            post_ops,
            || false,
        ) {
            Some(Ok((_, _, report))) => report,
            _ => panic!("expected Some(Ok)"),
        };
        assert_eq!(report(Vec::new()), None);
        assert_eq!(report(vec![status_is(false, "200")]), None);
        let r = report(vec![status_is(false, "500"), status_is(true, "200")]).unwrap();
        assert_eq!(r.results.len(), 1);
        assert_eq!(r.passed(), 1);
    }

    /// 后置操作 panic 只丢掉操作报告：响应视图照常准备，不整体变成「后台处理异常」。
    #[test]
    fn a_post_ops_panic_drops_only_the_report() {
        let op = PostOp {
            enabled: true,
            kind: PostOpKind::Assert {
                subject: ResponseSource::Status,
                op: AssertOp::Equals,
                expected: "200".into(),
            },
        };
        let result = prepare_guarded_with(
            meta(Some("application/json"), 7),
            mem(br#"{"a":1}"#),
            vec![op],
            None,
            |_, _, _| panic!("boom in post ops"),
            || false,
        );
        match result {
            Some(Ok((body, mut view, report))) => {
                assert!(report.is_none());
                assert_eq!(view.pretty.as_ref().unwrap().doc.text(), "{\n  \"a\": 1\n}");
                assert_eq!(view.ensure_raw(&body).unwrap().doc.text(), r#"{"a":1}"#);
                assert!(view.has_pretty());
            }
            other => panic!(
                "expected Some(Ok), got {:?}",
                other.map(|r| r.map(|(_, _, report)| report))
            ),
        }
    }

    #[test]
    fn image_response_prepares_gpu_preview_and_dimensions() {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);

        let v = prepare(Some("image/png"), &png);
        assert_eq!(v.kind, ContentKind::Binary);
        assert_eq!(v.media_mode, MediaViewMode::Preview);
        let img = v.image.as_ref().expect("PNG preview should be prepared");
        assert_eq!(img.format, DetectedImageFormat::Png);
        assert_eq!(img.dimensions, Some((640, 480)));
        assert_eq!(img.byte_len, png.len());
    }

    #[test]
    fn svg_response_prepares_preview_and_pretty_xml() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><rect width="120" height="60"/></svg>"#;
        let body = mem(svg);
        let mut v = ResponseView::prepare(meta(Some("image/svg+xml"), body.len()), &body);
        assert_eq!(v.kind, ContentKind::Xml);
        assert!(v.has_pretty());
        let img = v.image.as_ref().expect("SVG preview should be prepared");
        assert_eq!(img.format, DetectedImageFormat::Svg);
        assert_eq!(img.dimensions, Some((120, 60)));
        assert!(v.pretty.as_ref().unwrap().doc.text().contains("\n  <rect"));
        assert_eq!(
            v.ensure_raw(&body).unwrap().doc.text(),
            std::str::from_utf8(svg).unwrap()
        );
    }

    #[test]
    fn xml_and_html_support_pretty_raw_and_rehydrate() {
        let html = b"<!DOCTYPE html><html><body><p>Hi</p></body></html>";
        let body = mem(html);
        let mut v = ResponseView::prepare(meta(Some("text/html"), body.len()), &body);
        assert_eq!(v.kind, ContentKind::Html);
        assert!(v.has_pretty());
        assert!(v.can_pretty);
        let pretty_before = v.pretty.as_ref().unwrap().doc.text().to_string();
        assert!(pretty_before.contains("    <p>Hi</p>"));

        v.dehydrate();
        assert!(v.pretty.is_none());
        assert!(v.pretty_dehydrated);
        assert!(
            !v.rehydrate(&body),
            "small HTML rehydration completes synchronously"
        );
        assert_eq!(v.pretty.as_ref().unwrap().doc.text(), pretty_before);

        // Large XML (> PRETTY_SYNC_REHYDRATE_MAX_BYTES) defers rehydration to async task.
        let mut big_xml = Vec::with_capacity(PRETTY_SYNC_REHYDRATE_MAX_BYTES + 1024);
        big_xml.extend_from_slice(b"<root><item>");
        big_xml.resize(PRETTY_SYNC_REHYDRATE_MAX_BYTES + 64, b'x');
        big_xml.extend_from_slice(b"</item></root>");
        let big_body = mem(&big_xml);
        let mut big_view =
            ResponseView::prepare(meta(Some("application/xml"), big_body.len()), &big_body);
        assert_eq!(big_view.kind, ContentKind::Xml);
        assert!(big_view.can_pretty);
        big_view.dehydrate();
        assert!(big_view.pretty.is_none());
        assert!(
            big_view.rehydrate(&big_body),
            ">2 MiB XML must request async background rehydration instead of blocking UI thread"
        );
        assert!(big_view.pretty.is_none());
    }

    #[test]
    fn json_table_preserves_insertion_order_and_handles_sparse_and_nested_values() {
        let payload = br#"[
            {"z": 1, "a": "hello\nworld", "flag": true, "meta": {"k": 2}},
            {"a": null, "extra": [1, 2], "z": 3}
        ]"#;
        let table = JsonTable::extract(payload).expect("valid array of objects");
        let cols: Vec<&str> = table.columns.iter().map(|c| c.as_ref()).collect();
        assert_eq!(cols, vec!["z", "a", "flag", "meta", "extra"]);
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[0][0].as_ref(), "1");
        assert_eq!(table.rows[0][1].as_ref(), "hello⏎world");
        assert_eq!(table.rows[0][2].as_ref(), "true");
        assert_eq!(table.rows[0][3].as_ref(), r#"{"k":2}"#);
        assert_eq!(table.rows[0][4].as_ref(), "");
        assert_eq!(table.rows[1][0].as_ref(), "3");
        assert_eq!(table.rows[1][1].as_ref(), "null");
        assert_eq!(table.rows[1][2].as_ref(), "");
        assert_eq!(table.rows[1][4].as_ref(), "[1,2]");
        assert!(!table.truncated_rows);
        assert!(!table.truncated_cols);

        // ResponseView sniffs table eligibility without eagerly allocating JsonTable cells,
        // materializes on demand via ensure_json_table, and releases cells on dehydrate().
        let body = mem(payload);
        let mut v = ResponseView::prepare(meta(Some("application/json"), body.len()), &body);
        assert!(v.has_json_table());
        assert!(
            v.json_table.is_none(),
            "JsonTable must be deferred until Table mode is opened"
        );
        assert_eq!(v.json_mode, JsonBodyMode::Text);

        let lazy = v.ensure_json_table(&body).expect("lazy table extraction");
        assert_eq!(lazy.rows.len(), 2);
        assert!(v.json_table.is_some());

        v.dehydrate();
        assert!(
            v.json_table.is_none(),
            "dehydrate must release JsonTable memory in background tabs"
        );
        assert!(v.has_json_table());
    }

    #[test]
    fn json_table_rejects_non_object_arrays_and_empty_arrays() {
        assert!(JsonTable::extract(b"[]").is_none());
        assert!(JsonTable::extract(b"[{}]").is_none());
        assert!(JsonTable::extract(b"[1, 2, 3]").is_none());
        assert!(JsonTable::extract(br#"{"a": 1}"#).is_none());
        assert!(JsonTable::extract(br#"[{"a": 1}, "oops"]"#).is_none());
        assert!(JsonTable::extract(br#"[{"a": 1}"#).is_none());
        assert!(
            JsonTable::extract_cancellable(br#"[{"a": 1}]"#, || true).is_none(),
            "cancellation must return None"
        );
    }

    #[test]
    fn json_table_enforces_row_and_column_caps() {
        // 70 distinct columns -> capped at 64 with truncated_cols = true.
        let mut wide = String::from("[{");
        for i in 0..70 {
            if i > 0 {
                wide.push(',');
            }
            wide.push_str(&format!("\"c{i}\":{i}"));
        }
        wide.push_str("}]");
        let wide_table = JsonTable::extract(wide.as_bytes()).unwrap();
        assert_eq!(wide_table.columns.len(), JSON_TABLE_MAX_COLS);
        assert!(wide_table.truncated_cols);
        assert!(!wide_table.truncated_rows);

        // 10,005 rows -> capped at 10,000 with truncated_rows = true.
        let mut tall = String::from("[");
        for i in 0..(JSON_TABLE_MAX_ROWS + 5) {
            if i > 0 {
                tall.push(',');
            }
            tall.push_str(&format!("{{\"id\":{i}}}"));
        }
        tall.push(']');
        let tall_table = JsonTable::extract(tall.as_bytes()).unwrap();
        assert_eq!(tall_table.rows.len(), JSON_TABLE_MAX_ROWS);
        assert!(tall_table.truncated_rows);
        assert!(!tall_table.truncated_cols);
    }

    #[test]
    fn mislabeled_html_and_plain_json_responses_prepare_as_json_with_pretty_and_raw() {
        let raw_json = "{\n    \"code\":\"1\",\n    \"data\":[\n        {\"date\":\"\",\n        \"temperature\":\" ~ \"\n        }\n    ]\n}";
        for ct in ["text/html; charset=utf-8", "text/plain"] {
            let body = mem(raw_json.as_bytes());
            let mut v = ResponseView::prepare(meta(Some(ct), body.len()), &body);
            assert_eq!(v.kind, ContentKind::Json, "ct={ct}");
            assert!(v.has_pretty(), "ct={ct}");
            let pretty = v.pretty.as_ref().expect("pretty JSON doc").doc.text();
            assert!(
                pretty.contains("\n  \"code\": \"1\","),
                "expected 2-space pretty JSON for {ct}, got:\n{pretty}"
            );
            assert_eq!(
                v.ensure_raw(&body).expect("raw doc").doc.text(),
                raw_json,
                "raw must preserve untouched server indentation for {ct}"
            );
        }

        // > SNIFF_LEN payload under text/html starting with valid JSON prefix followed by HTML
        // must revert to Html rather than staying Json.
        let mut mixed = String::from("{\"pad\":\"");
        mixed.push_str(&"x".repeat(SNIFF_LEN + 1024));
        mixed.push_str("\"}<html><body>trailing</body></html>");
        let mixed_body = mem(mixed.as_bytes());
        let mixed_view = ResponseView::prepare(
            meta(Some("text/html; charset=utf-8"), mixed_body.len()),
            &mixed_body,
        );
        assert_eq!(mixed_view.kind, ContentKind::Html);
    }
}
