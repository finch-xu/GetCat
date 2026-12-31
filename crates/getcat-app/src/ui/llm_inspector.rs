//! Concise & Advanced-with-Directory LLM response views (both SSE/NDJSON and non-streaming JSON).
//!
//! Renders structured thinking blocks, individual tool call cards with JSON validation & parameter
//! tables, refusal notices, clean final answers, citations, logprobs confidence chips, normalized
//! token usage & latency KPIs + dual stacked distribution bars (zero pricing), gateway rate-limit
//! gauges, and the provider JSONPath ledger.

use std::sync::Arc;
use std::time::Duration;

use getcat_core::llm::{
    LedgerMetricKind, LlmReport, LlmTokenBreakdown, LlmToolCall, ProjectedLlm, RateLimitGauge,
    RateLimitKind, TokenCount, ToolCallKind, format_u64,
};
use getcat_core::sse::SseEventCategory;
use gpui_kit::base::SelectableText;
use gpui_kit::component::{
    ActiveTheme, Icon, IconName, Selectable, Sizable,
    button::{Button, ButtonVariants},
    clipboard::Clipboard,
    h_flex,
    scroll::Scrollbar,
    tab::TabBar,
    tag::Tag,
    text::TextView,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Div, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, Role, SharedString, Stateful, StatefulInteractiveElement, Styled, div, px,
    relative,
};

use crate::i18n::tr;
use crate::state::request_tab::{LlmJsonMode, LlmSectionId, RequestTab, SseBodyMode};
use crate::state::response::SseView;
use crate::ui::format_duration;
use crate::ui::result_viewer::MARKDOWN_RENDER_LIMIT;

/// Entry in the left Focus-only section rail.
struct OutlineEntry {
    id: LlmSectionId,
    ix: usize,
    is_telemetry: bool,
    label: SharedString,
    badge: Option<SharedString>,
    dot_color: Hsla,
    alert: bool,
}

fn format_token_share(tc: TokenCount, total_output: Option<u64>) -> SharedString {
    let tok = format_u64(tc.tokens);
    let pct = total_output
        .filter(|&t| t > 0)
        .map(|t| (tc.tokens as f64 / t as f64 * 100.0).round() as u64);
    match (tc.exact, pct) {
        (true, Some(p)) => tr!("llm_view.tok_share", tokens = tok, pct = p),
        (false, Some(p)) => tr!("llm_view.tok_share_est", tokens = tok, pct = p),
        (true, None) => format!("{tok} tok").into(),
        (false, None) => format!("~{tok} tok").into(),
    }
}

fn format_short_tokens(tc: TokenCount) -> SharedString {
    let tok = format_u64(tc.tokens);
    if tc.exact {
        tok.into()
    } else {
        format!("~{tok}").into()
    }
}

fn format_omitted_summary(report: &LlmReport, proj: &ProjectedLlm<'_>) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if proj.thinking.is_some() || report.redacted_thinking_count > 0 {
        let count_str = proj
            .breakdown
            .thinking
            .map(|tc| format_short_tokens(tc).to_string())
            .unwrap_or_else(|| "1".to_string());
        parts.push(tr!("llm_view.omitted_thinking", count = count_str).to_string());
    }
    if !report.tool_calls.is_empty() {
        parts.push(tr!("llm_view.omitted_tools", count = report.tool_calls.len()).to_string());
    }
    if !report.citations.is_empty() {
        parts.push(tr!("llm_view.omitted_citations", count = report.citations.len()).to_string());
    }
    if !report.refusal.is_empty() {
        parts.push(tr!("llm_view.omitted_refusal").to_string());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

fn ledger_metric_label(kind: LedgerMetricKind) -> SharedString {
    match kind {
        LedgerMetricKind::InputTotal => tr!("llm_view.ledger_metric_input_total"),
        LedgerMetricKind::InputUncached => tr!("llm_view.ledger_metric_input_uncached"),
        LedgerMetricKind::CacheRead => tr!("llm_view.ledger_metric_cache_read"),
        LedgerMetricKind::CacheWrite => tr!("llm_view.ledger_metric_cache_write"),
        LedgerMetricKind::ToolPrompt => tr!("llm_view.ledger_metric_tool_prompt"),
        LedgerMetricKind::AudioInput => tr!("llm_view.ledger_metric_audio_input"),
        LedgerMetricKind::OutputTotal => tr!("llm_view.ledger_metric_output_total"),
        LedgerMetricKind::ThinkingTokens => tr!("llm_view.ledger_metric_thinking"),
        LedgerMetricKind::ToolCallsTokens => tr!("llm_view.ledger_metric_tool_calls"),
        LedgerMetricKind::AnswerTokens => tr!("llm_view.ledger_metric_answer"),
        LedgerMetricKind::AudioOutput => tr!("llm_view.ledger_metric_audio_output"),
        LedgerMetricKind::AcceptedPrediction => tr!("llm_view.ledger_metric_pred_accepted"),
        LedgerMetricKind::RejectedPrediction => tr!("llm_view.ledger_metric_pred_rejected"),
    }
}

fn rate_limit_label(kind: RateLimitKind) -> SharedString {
    match kind {
        RateLimitKind::Requests => tr!("llm_view.rate_limit_requests"),
        RateLimitKind::Tokens => tr!("llm_view.rate_limit_tokens"),
        RateLimitKind::InputTokens => tr!("llm_view.rate_limit_input_tokens"),
        RateLimitKind::OutputTokens => tr!("llm_view.rate_limit_output_tokens"),
    }
}

fn dot(color: Hsla) -> Div {
    div()
        .flex_none()
        .w(px(7.))
        .h(px(7.))
        .rounded_full()
        .bg(color)
}

fn switch_to_advanced_action(
    is_sse: bool,
    cx: &mut Context<RequestTab>,
) -> impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static {
    cx.listener(move |this, _, window, cx| {
        if is_sse {
            this.set_sse_mode(SseBodyMode::Advanced, window, cx);
        } else {
            this.set_llm_json_mode(LlmJsonMode::Advanced, window, cx);
        }
    })
}

/// Actionable warning banner shown above the Body when the LLM response was truncated, refused,
/// or contains invalid/truncated tool-call JSON arguments.
pub fn render_llm_alert_banner(
    report: &LlmReport,
    is_sse: bool,
    in_advanced: bool,
    cx: &mut Context<RequestTab>,
) -> Option<AnyElement> {
    if !report.has_warning() {
        return None;
    }
    let is_danger = report.has_invalid_tool_json() || report.is_filtered_or_refused();
    let tone = if is_danger {
        cx.theme().danger
    } else {
        cx.theme().warning
    };
    let msg: SharedString = if report.has_invalid_tool_json() {
        tr!("llm_view.alert_invalid_tool_json")
    } else if report.is_truncated_finish() {
        let reason = report
            .meta
            .finish_reason
            .clone()
            .unwrap_or_else(|| "length".to_string());
        tr!("llm_view.alert_truncated", reason = reason)
    } else {
        tr!("llm_view.alert_refused")
    };
    Some(
        h_flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_1p5()
            .border_b_1()
            .border_color(tone.opacity(0.35))
            .bg(tone.opacity(0.10))
            .text_xs()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(cx.theme().foreground)
                    .child(msg),
            )
            .when(!in_advanced, |h| {
                let label = tr!("llm_view.switch_to_advanced");
                h.child(
                    Button::new("llm-alert-open-advanced")
                        .outline()
                        .xsmall()
                        .label(label.clone())
                        .accessibility_label(label)
                        .on_click(switch_to_advanced_action(is_sse, cx)),
                )
            })
            .into_any_element(),
    )
}

/// Slim top summary strip for Concise mode: model badge, answer tokens, TTFT, tok/s,
/// clickable omitted-blocks badge jumping to Advanced view, and Copy Answer action.
pub fn render_llm_concise_bar(
    report: &LlmReport,
    ttfb_fallback: Option<Duration>,
    parse_think_tags: bool,
    is_sse: bool,
    cx: &mut Context<RequestTab>,
) -> AnyElement {
    let proj = report.project(parse_think_tags);
    let muted = cx.theme().muted_foreground;
    let accent = crate::theme::accent_foreground(cx);
    let ttft = report.ttft.or(ttfb_fallback);
    let rate = report.tokens_per_s();
    let omitted = format_omitted_summary(report, &proj);
    let answer_copy = (!proj.answer.is_empty()).then(|| proj.answer.to_string());

    let answer_tok_label = proj.breakdown.answer.map(|tc| {
        let count = format_u64(tc.tokens);
        if tc.exact {
            tr!("llm_view.answer_tokens_exact", count = count)
        } else {
            tr!("llm_view.answer_tokens_est", count = count)
        }
    });

    h_flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x_3()
        .gap_y_1()
        .px_3()
        .py_1p5()
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary.opacity(0.22))
        .text_xs()
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .when_some(report.meta.model.clone(), |h, model| {
                    h.child(
                        Tag::custom(accent, accent, accent)
                            .outline()
                            .xsmall()
                            .child(model),
                    )
                })
                .when_some(answer_tok_label, |h, label| {
                    h.child(div().text_color(muted).child(label))
                })
                .when_some(ttft, |h, t| {
                    h.child(
                        div()
                            .text_color(muted)
                            .child(tr!("response.sse_stats_ttft", value = format_duration(t))),
                    )
                })
                .when_some(rate, |h, r| {
                    h.child(
                        div()
                            .text_color(muted)
                            .child(tr!("response.sse_stats_rate", rate = format!("{r:.1}"))),
                    )
                }),
        )
        .child(
            h_flex()
                .flex_none()
                .items_center()
                .gap_1p5()
                .when_some(omitted, |h, items| {
                    let banner = tr!("llm_view.omitted_banner", items = items);
                    h.child(
                        Button::new("llm-concise-omitted-btn")
                            .outline()
                            .xsmall()
                            .label(banner.clone())
                            .accessibility_label(banner)
                            .on_click(switch_to_advanced_action(is_sse, cx)),
                    )
                })
                .when_some(answer_copy, |h, text| {
                    h.child(
                        Clipboard::new("llm-concise-copy-answer")
                            .value(text)
                            .tooltip(tr!("llm_view.copy_answer")),
                    )
                }),
        )
        .into_any_element()
}

/// Guidance card shown in Concise mode when the model produced no final answer text
/// (e.g., pure tool-calling turn or reasoning-only truncation).
pub fn render_llm_empty_answer_card(
    report: &LlmReport,
    parse_think_tags: bool,
    is_sse: bool,
    cx: &mut Context<RequestTab>,
) -> AnyElement {
    let proj = report.project(parse_think_tags);
    let items = format_omitted_summary(report, &proj).unwrap_or_else(|| {
        report
            .meta
            .finish_reason
            .clone()
            .unwrap_or_else(|| "metadata".to_string())
    });
    let btn_label = tr!("llm_view.switch_to_advanced");

    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_6()
        .child(
            v_flex()
                .max_w(px(440.))
                .p_5()
                .gap_2p5()
                .items_center()
                .text_center()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().secondary.opacity(0.25))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(tr!("llm_view.no_answer_title")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tr!("llm_view.no_answer_desc", items = items)),
                )
                .child(
                    div().pt_1().child(
                        Button::new("llm-empty-open-advanced")
                            .primary()
                            .small()
                            .label(btn_label.clone())
                            .accessibility_label(btn_label)
                            .on_click(switch_to_advanced_action(is_sse, cx)),
                    ),
                ),
        )
        .into_any_element()
}

/// Complete Advanced LLM view: collapsible Focus-only left rail + full-panel sticky-header
/// right inspector for the selected section (Thinking, Tool Calls, Refusal, Answer, Citations,
/// Logprobs, Token Usage & Latency, Metadata & Rate Limits, and Provider JSONPath Ledger).
pub fn render_llm_advanced_view(
    tab: &RequestTab,
    report: &LlmReport,
    ttfb_fallback: Option<Duration>,
    cx: &mut Context<RequestTab>,
) -> AnyElement {
    let parse_think = tab.llm_parse_think_tags_cached;
    let proj = report.project(parse_think);
    let ledger_rows = report.ledger_rows(&proj.breakdown);

    let accent = crate::theme::accent_foreground(cx);
    let success = cx.theme().success;
    let warning = cx.theme().warning;
    let danger = cx.theme().danger;
    let info = cx.theme().info;
    let muted = cx.theme().muted_foreground;

    let mut entries: Vec<OutlineEntry> = Vec::new();
    let mut push_entry = |id: LlmSectionId,
                          is_telemetry: bool,
                          label: SharedString,
                          badge: Option<SharedString>,
                          dot_color: Hsla,
                          alert: bool| {
        let ix = entries.len();
        entries.push(OutlineEntry {
            id,
            ix,
            is_telemetry,
            label,
            badge,
            dot_color,
            alert,
        });
    };

    if proj.thinking.is_some() || report.redacted_thinking_count > 0 {
        let badge = proj.breakdown.thinking.map(format_short_tokens);
        push_entry(
            LlmSectionId::Thinking,
            false,
            tr!("llm_view.sec_thinking"),
            badge,
            info,
            false,
        );
    }

    for (i, tc) in report.tool_calls.iter().enumerate() {
        let name = if tc.name.is_empty() {
            "—".to_string()
        } else {
            tc.name.clone()
        };
        let badge = if !tc.json_valid {
            Some(SharedString::from("!"))
        } else {
            proj.breakdown
                .tool_calls
                .get(i)
                .copied()
                .map(format_short_tokens)
        };
        push_entry(
            LlmSectionId::ToolCall(i),
            false,
            tr!("llm_view.sec_tool_item", index = tc.index, name = name),
            badge,
            if tc.json_valid { warning } else { danger },
            !tc.json_valid,
        );
    }

    if !report.refusal.is_empty() {
        push_entry(
            LlmSectionId::Refusal,
            false,
            tr!("llm_view.sec_refusal"),
            None,
            danger,
            true,
        );
    }

    if !proj.answer.is_empty() {
        let badge = proj.breakdown.answer.map(format_short_tokens);
        push_entry(
            LlmSectionId::Answer,
            false,
            tr!("llm_view.sec_answer"),
            badge,
            success,
            false,
        );
    }

    if !report.citations.is_empty() {
        push_entry(
            LlmSectionId::Citations,
            false,
            tr!("llm_view.sec_citations"),
            Some(SharedString::from(report.citations.len().to_string())),
            accent,
            false,
        );
    }

    if !report.logprobs.is_empty() {
        push_entry(
            LlmSectionId::Logprobs,
            false,
            tr!("llm_view.sec_logprobs"),
            Some(SharedString::from(report.logprobs.len().to_string())),
            info,
            false,
        );
    }

    // Telemetry group
    let usage_badge = proj
        .breakdown
        .total_tokens
        .map(|n| SharedString::from(format_u64(n)));
    push_entry(
        LlmSectionId::Usage,
        true,
        tr!("llm_view.sec_usage"),
        usage_badge,
        accent,
        report.is_truncated_finish(),
    );

    let has_meta = report.meta.model.is_some()
        || report.meta.response_id.is_some()
        || report.meta.finish_reason.is_some()
        || !report.gateway.rate_limits.is_empty()
        || !report.gateway.gateway_kv.is_empty();
    if has_meta {
        let rl_badge = (!report.gateway.rate_limits.is_empty())
            .then(|| SharedString::from(report.gateway.rate_limits.len().to_string()));
        push_entry(
            LlmSectionId::Metadata,
            true,
            tr!("llm_view.sec_meta"),
            rl_badge,
            muted,
            false,
        );
    }

    if !ledger_rows.is_empty() {
        push_entry(
            LlmSectionId::Ledger,
            true,
            tr!("llm_view.sec_ledger"),
            Some(SharedString::from(ledger_rows.len().to_string())),
            muted,
            false,
        );
    }

    let active_section = tab
        .llm_adv
        .active_section
        .filter(|active| entries.iter().any(|e| e.id == *active))
        .or_else(|| entries.first().map(|e| e.id));

    let collapsed = tab.llm_adv.outline_collapsed;

    // Compact left rail without any visible title or mode switcher.
    let outline_rail = (!collapsed).then(|| {
        let content_items: Vec<AnyElement> = entries
            .iter()
            .filter(|e| !e.is_telemetry)
            .map(|e| render_outline_item(e, active_section == Some(e.id), cx))
            .collect();
        let telemetry_items: Vec<AnyElement> = entries
            .iter()
            .filter(|e| e.is_telemetry)
            .map(|e| render_outline_item(e, active_section == Some(e.id), cx))
            .collect();
        let has_both_groups = !content_items.is_empty() && !telemetry_items.is_empty();

        v_flex()
            .flex_none()
            .w(px(188.))
            .h_full()
            .min_h_0()
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary.opacity(0.14))
            .child(
                h_flex()
                    .flex_none()
                    .h(px(36.))
                    .px_2()
                    .items_center()
                    .justify_end()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("llm-outline-collapse")
                            .ghost()
                            .xsmall()
                            .icon(IconName::PanelLeftClose)
                            .accessibility_label(tr!("llm_view.outline_toggle_aria"))
                            .tooltip(tr!("llm_view.outline_toggle_aria"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_llm_outline_collapsed(cx);
                            })),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(
                        v_flex()
                            .id("llm-adv-outline")
                            .role(Role::Group)
                            .aria_label(tr!("llm_view.mode_advanced"))
                            .size_full()
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&tab.llm_adv.outline_scroll)
                            .p_1p5()
                            .gap_0p5()
                            .when(!content_items.is_empty(), |v| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .px_2()
                                        .pt_1()
                                        .pb_1()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(muted)
                                        .child(tr!("llm_view.group_content")),
                                )
                                .children(content_items)
                            })
                            .when(has_both_groups, |v| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .mx_2()
                                        .my_1p5()
                                        .h(px(1.))
                                        .bg(cx.theme().border.opacity(0.7)),
                                )
                            })
                            .when(!telemetry_items.is_empty(), |v| {
                                v.child(
                                    div()
                                        .flex_none()
                                        .px_2()
                                        .pt_1()
                                        .pb_1()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(muted)
                                        .child(tr!("llm_view.group_telemetry")),
                                )
                                .children(telemetry_items)
                            }),
                    )
                    .child(Scrollbar::vertical(&tab.llm_adv.outline_scroll)),
            )
    });

    let expand_btn = collapsed.then(|| {
        Button::new("llm-outline-expand")
            .ghost()
            .xsmall()
            .icon(Icon::new(gpui_kit::assets::IconName::Layers))
            .accessibility_label(tr!("llm_view.outline_toggle_aria"))
            .tooltip(tr!("llm_view.outline_toggle_aria"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.toggle_llm_outline_collapsed(cx);
            }))
            .into_any_element()
    });

    let panel: AnyElement = match active_section {
        Some(sec) => render_focused_section(
            tab,
            report,
            &proj,
            &ledger_rows,
            ttfb_fallback,
            sec,
            expand_btn,
            cx,
        ),
        None => div().flex_1().min_w_0().h_full().into_any_element(),
    };

    h_flex()
        .size_full()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .children(outline_rail)
        .child(
            v_flex()
                .id("llm-adv-content")
                .role(Role::Group)
                .aria_label(tr!("llm_view.mode_advanced"))
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h_0()
                .bg(cx.theme().background)
                .child(panel),
        )
        .into_any_element()
}

fn render_outline_item(
    entry: &OutlineEntry,
    selected: bool,
    cx: &mut Context<RequestTab>,
) -> AnyElement {
    let section_id = entry.id;
    let ix = entry.ix;
    let accent = crate::theme::accent_foreground(cx);
    let bg = if selected {
        cx.theme().secondary.opacity(0.9)
    } else if entry.alert {
        cx.theme().danger.opacity(0.08)
    } else {
        cx.theme().transparent
    };
    let text_color = if entry.alert {
        cx.theme().danger
    } else if selected {
        cx.theme().foreground
    } else {
        cx.theme().muted_foreground
    };

    h_flex()
        .id(("llm-outline-item", ix))
        .flex_none()
        .w_full()
        .min_w_0()
        .relative()
        .px_2()
        .py_1p5()
        .gap_1p5()
        .items_center()
        .rounded(cx.theme().radius)
        .bg(bg)
        .hover(|s| s.bg(cx.theme().secondary.opacity(0.55)))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_llm_section(section_id, cx);
        }))
        .when(selected, |h| {
            h.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(5.))
                    .bottom(px(5.))
                    .w(px(2.5))
                    .rounded_full()
                    .bg(if entry.alert {
                        cx.theme().danger
                    } else {
                        accent
                    }),
            )
        })
        .child(dot(entry.dot_color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .when(selected, |d| d.font_weight(FontWeight::MEDIUM))
                .text_color(text_color)
                .child(entry.label.clone()),
        )
        .when_some(entry.badge.clone(), |h, badge| {
            h.child(
                div()
                    .flex_none()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(if entry.alert {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(badge),
            )
        })
        .into_any_element()
}

fn section_header_bar(
    expand_btn: Option<AnyElement>,
    left: impl IntoElement,
    right: Option<AnyElement>,
    border_color: Hsla,
    bg_color: Hsla,
) -> Div {
    h_flex()
        .flex_none()
        .w_full()
        .min_h(px(36.))
        .px_3()
        .py_1p5()
        .gap_2()
        .flex_wrap()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(border_color)
        .bg(bg_color)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .when_some(expand_btn, |h, btn| h.child(btn))
                .child(left),
        )
        .when_some(right, |h, r| h.child(r))
}

fn section_scroll_body(
    id: impl Into<gpui_kit::ElementId>,
    scroll: &gpui_kit::ScrollHandle,
    aria: SharedString,
    content: impl IntoElement,
    cx: &App,
) -> AnyElement {
    let _ = cx;
    div()
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(
            v_flex()
                .id(id)
                .role(Role::Group)
                .aria_label(aria)
                .size_full()
                .min_w_0()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .p_3()
                .gap_3()
                .child(content),
        )
        .child(Scrollbar::vertical(scroll))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_focused_section(
    tab: &RequestTab,
    report: &LlmReport,
    proj: &ProjectedLlm<'_>,
    ledger_rows: &[getcat_core::llm::UsageLedgerRow],
    ttfb_fallback: Option<Duration>,
    section: LlmSectionId,
    expand_btn: Option<AnyElement>,
    cx: &mut Context<RequestTab>,
) -> AnyElement {
    match section {
        LlmSectionId::Thinking => render_thinking_section(tab, report, proj, expand_btn, cx),
        LlmSectionId::ToolCall(i) => match report.tool_calls.get(i) {
            Some(tc) => render_tool_call_section(tab, tc, i, &proj.breakdown, expand_btn, cx),
            None => div().flex_1().min_h_0().into_any_element(),
        },
        LlmSectionId::Refusal => render_refusal_section(tab, report, expand_btn, cx),
        LlmSectionId::Answer => render_answer_section(tab, proj, expand_btn, cx),
        LlmSectionId::Citations => render_citations_section(tab, report, expand_btn, cx),
        LlmSectionId::Logprobs => render_logprobs_section(tab, report, expand_btn, cx),
        LlmSectionId::Usage => {
            render_usage_section(tab, report, proj, ttfb_fallback, expand_btn, cx)
        }
        LlmSectionId::Metadata => render_metadata_section(tab, report, expand_btn, cx),
        LlmSectionId::Ledger => render_ledger_section(tab, ledger_rows, expand_btn, cx),
    }
}

fn render_thinking_section(
    tab: &RequestTab,
    report: &LlmReport,
    proj: &ProjectedLlm<'_>,
    expand_btn: Option<AnyElement>,
    cx: &mut Context<RequestTab>,
) -> AnyElement {
    let info = cx.theme().info;
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let header_bg = cx.theme().secondary.opacity(0.16);
    let raw_mode = tab.llm_adv.think_raw;
    let think_text = proj.thinking.as_deref().unwrap_or("");
    let tok_badge = proj
        .breakdown
        .thinking
        .map(|tc| format_token_share(tc, proj.breakdown.output_total));
    let dur_label = report
        .thinking_duration()
        .map(|d| tr!("llm_view.thinking_duration", duration = format_duration(d)));

    let left = h_flex()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .child(dot(info))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr!("llm_view.sec_thinking")),
        )
        .when_some(tok_badge, |h, label| {
            h.child(
                Tag::custom(info, info, info)
                    .outline()
                    .xsmall()
                    .child(label),
            )
        })
        .when_some(dur_label, |h, label| {
            h.child(div().text_xs().text_color(muted).child(label))
        })
        .when(report.thinking_signature.is_some(), |h| {
            h.child(
                Tag::custom(muted, muted, muted)
                    .outline()
                    .xsmall()
                    .child(tr!("llm_view.thinking_signed")),
            )
        })
        .when(report.redacted_thinking_count > 0, |h| {
            h.child(
                Tag::custom(muted, muted, muted)
                    .outline()
                    .xsmall()
                    .child(tr!(
                        "llm_view.thinking_redacted",
                        count = report.redacted_thinking_count
                    )),
            )
        });

    let right = (!think_text.is_empty()).then(|| {
        h_flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(
                TabBar::new("llm-think-mode")
                    .segmented()
                    .xsmall()
                    .selected_index(if raw_mode { 1 } else { 0 })
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.set_llm_think_raw(*ix == 1, cx);
                    }))
                    .child(tr!("llm_view.render_mode"))
                    .child(tr!("llm_view.plain_mode")),
            )
            .child(
                Clipboard::new("llm-copy-thinking")
                    .value(think_text.to_string())
                    .tooltip(tr!("llm_view.copy_thinking")),
            )
            .into_any_element()
    });

    // Always wrap body in `.flex_none()` so GPUI/Taffy computes intrinsic height and scrolls.
    let body: AnyElement = if think_text.is_empty() {
        div()
            .flex_none()
            .p_2()
            .text_xs()
            .text_color(muted)
            .child(tr!(
                "llm_view.thinking_redacted",
                count = report.redacted_thinking_count
            ))
            .into_any_element()
    } else if !raw_mode && think_text.len() <= MARKDOWN_RENDER_LIMIT {
        div()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_1()
            .text_sm()
            .child(
                TextView::markdown(
                    SharedString::from(format!("llm-think-md-{}", tab.id)),
                    SharedString::from(think_text.to_string()),
                )
                .selectable(true),
            )
            .into_any_element()
    } else {
        div()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_1()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(cx.theme().mono_font_size)
            .child(SelectableText::new(
                "llm-think-raw-text",
                SharedString::from(think_text.to_string()),
            ))
            .into_any_element()
    };

    v_flex()
        .id("llm-card-thinking")
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn, left, right, border, header_bg,
        ))
        .child(section_scroll_body(
            "llm-body-thinking",
            &tab.llm_adv.content_scroll,
            tr!("llm_view.sec_thinking"),
            body,
            cx,
        ))
        .into_any_element()
}

fn render_tool_call_section(
    tab: &RequestTab,
    tc: &LlmToolCall,
    tool_ix: usize,
    breakdown: &LlmTokenBreakdown,
    expand_btn: Option<AnyElement>,
    cx: &mut Context<RequestTab>,
) -> AnyElement {
    let warning = cx.theme().warning;
    let danger = cx.theme().danger;
    let success = cx.theme().success;
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let header_bg = if tc.json_valid {
        cx.theme().secondary.opacity(0.16)
    } else {
        danger.opacity(0.06)
    };
    let kind_label: SharedString = match &tc.kind {
        ToolCallKind::Function => tr!("llm_view.tool_function"),
        ToolCallKind::Custom => tr!("llm_view.tool_custom"),
        ToolCallKind::ServerTool { category } => {
            if category.is_empty() {
                tr!("llm_view.tool_server")
            } else {
                format!("{} · {category}", tr!("llm_view.tool_server")).into()
            }
        }
    };
    let tok_badge = breakdown
        .tool_calls
        .get(tool_ix)
        .copied()
        .map(|cnt| format_token_share(cnt, breakdown.output_total));
    let has_table = !tc.argument_pairs.is_empty();
    let show_table = has_table && tab.llm_adv.tool_kv_mode.contains(&tool_ix);
    let args_display = tc
        .pretty_arguments
        .as_deref()
        .unwrap_or(&tc.raw_arguments)
        .to_string();
    let args_copy = args_display.clone();

    let left = h_flex()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .child(dot(if tc.json_valid { warning } else { danger }))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(muted)
                .child(format!("#{}", tc.index)),
        )
        .child(
            Tag::custom(warning, warning, warning)
                .outline()
                .xsmall()
                .child(kind_label),
        )
        .child(
            div()
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .font_weight(FontWeight::SEMIBOLD)
                .child(if tc.name.is_empty() {
                    "—".to_string()
                } else {
                    tc.name.clone()
                }),
        )
        .when(!tc.call_id.is_empty(), |h| {
            h.child(
                div()
                    .text_xs()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(muted)
                    .child(tc.call_id.clone()),
            )
        })
        .child(if tc.json_valid {
            Tag::custom(success, success, success)
                .outline()
                .xsmall()
                .child(tr!("llm_view.tool_json_valid"))
        } else {
            Tag::custom(danger, danger, danger)
                .outline()
                .xsmall()
                .child(tr!("llm_view.tool_json_invalid"))
        })
        .when_some(tok_badge, |h, label| {
            h.child(
                Tag::custom(muted, muted, muted)
                    .outline()
                    .xsmall()
                    .child(label),
            )
        });

    let right = Some(
        h_flex()
            .flex_none()
            .items_center()
            .gap_1()
            .when(has_table, |h| {
                h.child(
                    TabBar::new(("llm-tool-view-toggle", tool_ix))
                        .segmented()
                        .xsmall()
                        .selected_index(if show_table { 1 } else { 0 })
                        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                            this.set_llm_tool_kv_mode(tool_ix, *ix == 1, cx);
                        }))
                        .child(tr!("llm_view.tool_view_json"))
                        .child(tr!("llm_view.tool_view_table")),
                )
            })
            .child(
                Clipboard::new(("llm-copy-tool-args", tool_ix))
                    .value(args_copy)
                    .tooltip(tr!("llm_view.copy_args")),
            )
            .into_any_element(),
    );

    let main_block: AnyElement = if show_table {
        v_flex()
            .flex_none()
            .w_full()
            .min_w_0()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_1p5()
                    .gap_2()
                    .bg(cx.theme().secondary.opacity(0.28))
                    .border_b_1()
                    .border_color(border)
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted)
                    .child(
                        div()
                            .w(relative(0.32))
                            .min_w(px(100.))
                            .max_w(px(220.))
                            .flex_none()
                            .child(tr!("llm_view.tool_col_key")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(tr!("llm_view.tool_col_value")),
                    ),
            )
            .children(
                tc.argument_pairs
                    .iter()
                    .enumerate()
                    .map(|(row_ix, (k, v))| {
                        h_flex()
                            .id(("llm-tool-kv-row", tool_ix * 1024 + row_ix))
                            .flex_none()
                            .px_3()
                            .py_1p5()
                            .gap_2()
                            .items_start()
                            .when(row_ix % 2 == 1, |h| {
                                h.bg(cx.theme().secondary.opacity(0.08))
                            })
                            .when(row_ix + 1 < tc.argument_pairs.len(), |h| {
                                h.border_b_1().border_color(border.opacity(0.5))
                            })
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(cx.theme().mono_font_size)
                            .child(
                                div()
                                    .w(relative(0.32))
                                    .min_w(px(100.))
                                    .max_w(px(220.))
                                    .flex_none()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(SelectableText::new(
                                        ("llm-tool-k", tool_ix * 1024 + row_ix),
                                        SharedString::from(k.clone()),
                                    )),
                            )
                            .child(div().flex_1().min_w_0().child(SelectableText::new(
                                ("llm-tool-v", tool_ix * 1024 + row_ix),
                                SharedString::from(v.clone()),
                            )))
                    }),
            )
            .into_any_element()
    } else if args_display.is_empty() {
        div()
            .flex_none()
            .p_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(border)
            .bg(cx.theme().secondary.opacity(0.14))
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            .text_color(muted)
            .child("{}")
            .into_any_element()
    } else {
        div()
            .id(("llm-tool-json-scroll", tool_ix))
            .flex_none()
            .w_full()
            .min_w_0()
            .overflow_x_scroll()
            .p_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(border)
            .bg(cx.theme().secondary.opacity(0.14))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(cx.theme().mono_font_size)
            .child(SelectableText::new(
                ("llm-tool-json", tool_ix),
                SharedString::from(args_display),
            ))
            .into_any_element()
    };

    let body = v_flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .gap_3()
        .child(main_block)
        .when_some(tc.server_result.clone(), |v, summary| {
            v.child(
                div()
                    .flex_none()
                    .p_3()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().secondary.opacity(0.18))
                    .text_xs()
                    .text_color(cx.theme().foreground)
                    .child(tr!("llm_view.tool_server_result", summary = summary)),
            )
        });

    let aria_name = tr!(
        "llm_view.sec_tool_item",
        index = tc.index,
        name = if tc.name.is_empty() {
            "—".to_string()
        } else {
            tc.name.clone()
        }
    );

    v_flex()
        .id(("llm-card-tool", tool_ix))
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn, left, right, border, header_bg,
        ))
        .when_some(tc.json_error.clone(), |v, err| {
            v.child(
                div()
                    .flex_none()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(danger.opacity(0.35))
                    .bg(danger.opacity(0.08))
                    .text_xs()
                    .text_color(danger)
                    .child(err),
            )
        })
        .child(section_scroll_body(
            ("llm-body-tool", tool_ix),
            &tab.llm_adv.content_scroll,
            aria_name,
            body,
            cx,
        ))
        .into_any_element()
}

fn render_refusal_section(
    tab: &RequestTab,
    report: &LlmReport,
    expand_btn: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let danger = cx.theme().danger;
    let left = h_flex().items_center().gap_1p5().child(dot(danger)).child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(danger)
            .child(tr!("llm_view.sec_refusal")),
    );
    let body = div()
        .flex_none()
        .w_full()
        .min_w_0()
        .p_3()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(danger.opacity(0.45))
        .bg(danger.opacity(0.07))
        .text_sm()
        .child(SelectableText::new(
            "llm-refusal-text",
            SharedString::from(report.refusal.clone()),
        ));

    v_flex()
        .id("llm-card-refusal")
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn,
            left,
            None,
            danger.opacity(0.35),
            danger.opacity(0.08),
        ))
        .child(section_scroll_body(
            "llm-body-refusal",
            &tab.llm_adv.content_scroll,
            tr!("llm_view.sec_refusal"),
            body,
            cx,
        ))
        .into_any_element()
}

fn render_answer_section(
    tab: &RequestTab,
    proj: &ProjectedLlm<'_>,
    expand_btn: Option<AnyElement>,
    cx: &mut Context<RequestTab>,
) -> AnyElement {
    let success = cx.theme().success;
    let border = cx.theme().border;
    let header_bg = cx.theme().secondary.opacity(0.16);
    let raw_mode = tab.llm_adv.answer_raw;
    let answer = proj.answer;
    let tok_badge = proj
        .breakdown
        .answer
        .map(|tc| format_token_share(tc, proj.breakdown.output_total));

    let left = h_flex()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .child(dot(success))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr!("llm_view.sec_answer")),
        )
        .when_some(tok_badge, |h, label| {
            h.child(
                Tag::custom(success, success, success)
                    .outline()
                    .xsmall()
                    .child(label),
            )
        });

    let right = Some(
        h_flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(
                TabBar::new("llm-answer-mode")
                    .segmented()
                    .xsmall()
                    .selected_index(if raw_mode { 1 } else { 0 })
                    .on_click(cx.listener(|this, ix: &usize, _, cx| {
                        this.set_llm_answer_raw(*ix == 1, cx);
                    }))
                    .child(tr!("llm_view.render_mode"))
                    .child(tr!("llm_view.plain_mode")),
            )
            .child(
                Clipboard::new("llm-copy-answer")
                    .value(answer.to_string())
                    .tooltip(tr!("llm_view.copy_answer")),
            )
            .into_any_element(),
    );

    let body: AnyElement = if !raw_mode && answer.len() <= MARKDOWN_RENDER_LIMIT {
        div()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_1()
            .text_sm()
            .child(
                TextView::markdown(
                    SharedString::from(format!("llm-answer-md-{}", tab.id)),
                    SharedString::from(answer.to_string()),
                )
                .selectable(true),
            )
            .into_any_element()
    } else {
        div()
            .flex_none()
            .w_full()
            .min_w_0()
            .px_1()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(cx.theme().mono_font_size)
            .child(SelectableText::new(
                "llm-answer-raw-text",
                SharedString::from(answer.to_string()),
            ))
            .into_any_element()
    };

    v_flex()
        .id("llm-card-answer")
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn, left, right, border, header_bg,
        ))
        .child(section_scroll_body(
            "llm-body-answer",
            &tab.llm_adv.content_scroll,
            tr!("llm_view.sec_answer"),
            body,
            cx,
        ))
        .into_any_element()
}

fn render_citations_section(
    tab: &RequestTab,
    report: &LlmReport,
    expand_btn: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let accent = crate::theme::accent_foreground(cx);
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let header_bg = cx.theme().secondary.opacity(0.16);

    let left = h_flex()
        .items_center()
        .gap_1p5()
        .child(dot(accent))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr!("llm_view.sec_citations")),
        )
        .child(
            Tag::custom(accent, accent, accent)
                .outline()
                .xsmall()
                .child(report.citations.len().to_string()),
        );

    let body = v_flex().flex_none().w_full().min_w_0().gap_2().children(
        report.citations.iter().enumerate().map(|(ix, cite)| {
            v_flex()
                .id(("llm-cite", ix))
                .flex_none()
                .w_full()
                .min_w_0()
                .p_3()
                .gap_1()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(border.opacity(0.8))
                .bg(cx.theme().secondary.opacity(0.1))
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_start()
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(accent)
                                .child(format!("[{}]", ix + 1)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(cite.title.clone()),
                        ),
                )
                .when_some(cite.url.clone(), |v, url| {
                    v.child(
                        div()
                            .min_w_0()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(muted)
                            .child(SelectableText::new(
                                ("llm-cite-url", ix),
                                SharedString::from(url),
                            )),
                    )
                })
                .when_some(cite.snippet.clone(), |v, snippet| {
                    v.child(div().min_w_0().text_xs().text_color(muted).child(snippet))
                })
        }),
    );

    v_flex()
        .id("llm-card-citations")
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn, left, None, border, header_bg,
        ))
        .child(section_scroll_body(
            "llm-body-citations",
            &tab.llm_adv.content_scroll,
            tr!("llm_view.sec_citations"),
            body,
            cx,
        ))
        .into_any_element()
}

fn render_logprobs_section(
    tab: &RequestTab,
    report: &LlmReport,
    expand_btn: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let info = cx.theme().info;
    let success = cx.theme().success;
    let warning = cx.theme().warning;
    let danger = cx.theme().danger;
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let header_bg = cx.theme().secondary.opacity(0.16);

    let left = h_flex()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .child(dot(info))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr!("llm_view.sec_logprobs")),
        )
        .child(
            Tag::custom(info, info, info)
                .outline()
                .xsmall()
                .child(report.logprobs.len().to_string()),
        );

    let body = v_flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .gap_2p5()
        .child(
            div()
                .flex_none()
                .text_xs()
                .text_color(muted)
                .child(tr!("llm_view.logprobs_hint")),
        )
        .child(
            h_flex()
                .flex_none()
                .w_full()
                .flex_wrap()
                .gap_1p5()
                .children(report.logprobs.iter().enumerate().map(|(ix, lp)| {
                    let color = if lp.prob_pct >= 85.0 {
                        success
                    } else if lp.prob_pct >= 60.0 {
                        warning
                    } else {
                        danger
                    };
                    let escaped = lp.token.replace('\n', "\\n").replace('\t', "\\t");
                    let mut tip = format!("logprob: {:.3} ({:.1}%)", lp.logprob, lp.prob_pct);
                    if !lp.top_alternatives.is_empty() {
                        tip.push_str(" | alt: ");
                        let alts: Vec<String> = lp
                            .top_alternatives
                            .iter()
                            .take(3)
                            .map(|(tok, pct)| format!("{} ({:.1}%)", tok.replace('\n', "\\n"), pct))
                            .collect();
                        tip.push_str(&alts.join(", "));
                    }
                    div()
                        .id(("llm-lp", ix))
                        .px_1p5()
                        .py_0p5()
                        .rounded(cx.theme().radius)
                        .border_1()
                        .border_color(color.opacity(0.45))
                        .bg(color.opacity(0.12))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_xs()
                        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                        .child(
                            h_flex().gap_1().items_center().child(escaped).child(
                                div()
                                    .text_color(color)
                                    .child(format!("{:.0}%", lp.prob_pct)),
                            ),
                        )
                })),
        );

    v_flex()
        .id("llm-card-logprobs")
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn, left, None, border, header_bg,
        ))
        .child(section_scroll_body(
            "llm-body-logprobs",
            &tab.llm_adv.content_scroll,
            tr!("llm_view.sec_logprobs"),
            body,
            cx,
        ))
        .into_any_element()
}

fn kpi_card(
    id: &'static str,
    title: SharedString,
    value: SharedString,
    tag: Option<(SharedString, Hsla)>,
    sub: SharedString,
    cx: &App,
) -> Stateful<Div> {
    let muted = cx.theme().muted_foreground;
    v_flex()
        .id(id)
        .flex_1()
        .min_w_0()
        .p_3()
        .gap_1p5()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary.opacity(0.14))
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_1()
                .child(div().text_xs().text_color(muted).child(title))
                .when_some(tag, |h, (lbl, color)| {
                    h.child(
                        Tag::custom(color, color, color)
                            .outline()
                            .xsmall()
                            .child(lbl),
                    )
                }),
        )
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .font_family(cx.theme().mono_font_family.clone())
                .truncate()
                .child(value),
        )
        .child(div().text_xs().text_color(muted).child(sub))
}

fn render_stacked_bar(
    title: SharedString,
    segments: &[(SharedString, u64, Hsla)],
    cx: &App,
) -> Option<AnyElement> {
    let non_zero: Vec<&(SharedString, u64, Hsla)> =
        segments.iter().filter(|(_, n, _)| *n > 0).collect();
    let total: u64 = non_zero.iter().map(|(_, n, _)| *n).sum();
    if total == 0 {
        return None;
    }
    let muted = cx.theme().muted_foreground;

    // Normalize clamped weights so tiny segments remain visible while summing to exactly 1.0.
    let raw_weights: Vec<f32> = non_zero
        .iter()
        .map(|(_, n, _)| (*n as f32 / total as f32).max(0.015))
        .collect();
    let weight_sum: f32 = raw_weights.iter().sum();

    Some(
        v_flex()
            .flex_none()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(muted)
                            .child(format!("{} tok", format_u64(total))),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .h(px(10.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(cx.theme().secondary.opacity(0.45))
                    .children(
                        non_zero
                            .iter()
                            .zip(raw_weights.iter())
                            .map(|((_, _, color), w)| {
                                let frac = *w / weight_sum;
                                div().h_full().w(relative(frac)).bg(*color)
                            }),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_3()
                    .gap_y_1()
                    .children(non_zero.iter().map(|(label, n, color)| {
                        let pct = *n as f64 / total as f64 * 100.0;
                        h_flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .child(dot(*color))
                            .child(div().text_color(muted).child(label.clone()))
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(format!("{} ({pct:.0}%)", format_u64(*n))),
                            )
                    })),
            )
            .into_any_element(),
    )
}

fn render_usage_section(
    tab: &RequestTab,
    report: &LlmReport,
    proj: &ProjectedLlm<'_>,
    ttfb_fallback: Option<Duration>,
    expand_btn: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let b = &proj.breakdown;
    let accent = crate::theme::accent_foreground(cx);
    let success = cx.theme().success;
    let warning = cx.theme().warning;
    let danger = cx.theme().danger;
    let info = cx.theme().info;
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let header_bg = cx.theme().secondary.opacity(0.16);

    let total_val: SharedString = b
        .total_tokens
        .map(format_u64)
        .unwrap_or_else(|| "—".to_string())
        .into();
    let in_str = b
        .input_total
        .map(format_u64)
        .unwrap_or_else(|| "—".to_string());
    let out_str = b
        .output_total
        .map(format_u64)
        .unwrap_or_else(|| "—".to_string());

    let (cache_val, cache_tag) = match b.cache_hit_rate_pct {
        Some(pct) if pct > 0.0 => (
            SharedString::from(format!("{pct:.1}%")),
            Some((tr!("llm_view.kpi_cache_hit_tag"), success)),
        ),
        _ => (
            SharedString::from("—"),
            Some((tr!("llm_view.kpi_cache_miss_tag"), muted)),
        ),
    };
    let cache_sub = tr!(
        "llm_view.kpi_cache_sub",
        read = b.cache_read.map(format_u64).unwrap_or_else(|| "0".into()),
        uncached = b
            .input_uncached
            .map(format_u64)
            .unwrap_or_else(|| "0".into()),
        write = b.cache_write.map(format_u64).unwrap_or_else(|| "0".into()),
    );

    let latency_val: SharedString = match report.tokens_per_s() {
        Some(tps) => format!("{tps:.1} tok/s").into(),
        None => format_duration(report.total_duration).into(),
    };
    let ttft_str = report
        .ttft
        .or(ttfb_fallback)
        .map(format_duration)
        .unwrap_or_else(|| "—".to_string());
    let ttfa_str = report
        .first_answer
        .map(format_duration)
        .unwrap_or_else(|| "—".to_string());
    let latency_sub = tr!("llm_view.kpi_latency_sub", ttft = ttft_str, ttfa = ttfa_str);

    let finish_val: SharedString = report
        .meta
        .finish_reason
        .clone()
        .unwrap_or_else(|| "—".to_string())
        .into();
    let finish_tag = if report.has_warning() {
        Some((tr!("llm_view.kpi_finish_warn"), danger))
    } else {
        Some((tr!("llm_view.kpi_finish_ok"), success))
    };
    let finish_sub = tr!(
        "llm_view.kpi_finish_sub",
        think = b
            .thinking
            .map(|tc| format_short_tokens(tc).to_string())
            .unwrap_or_else(|| "0".into()),
        tools = report.tool_calls.len(),
        events = report.event_count,
    );

    let mut input_segments: Vec<(SharedString, u64, Hsla)> = Vec::new();
    if let Some(n) = b.cache_read {
        input_segments.push((tr!("llm_view.legend_cache_read"), n, success));
    }
    if let Some(n) = b.cache_write {
        input_segments.push((tr!("llm_view.legend_cache_write"), n, info));
    }
    if let Some(n) = b.input_uncached {
        input_segments.push((tr!("llm_view.legend_input_uncached"), n, accent));
    }
    if let Some(n) = b.tool_prompt {
        input_segments.push((tr!("llm_view.legend_tool_prompt"), n, warning));
    }
    if let Some(n) = b.audio_input {
        input_segments.push((tr!("llm_view.legend_audio_input"), n, muted));
    }

    let mut output_segments: Vec<(SharedString, u64, Hsla)> = Vec::new();
    if let Some(tc) = b.thinking {
        output_segments.push((tr!("llm_view.legend_thinking"), tc.tokens, info));
    }
    if let Some(tc) = b.tool_calls_total {
        output_segments.push((
            tr!(
                "llm_view.legend_tool_calls",
                count = report.tool_calls.len()
            ),
            tc.tokens,
            warning,
        ));
    }
    if let Some(tc) = b.answer {
        output_segments.push((tr!("llm_view.legend_answer"), tc.tokens, success));
    }
    if let Some(n) = b.audio_output {
        output_segments.push((tr!("llm_view.legend_audio_output"), n, accent));
    }
    if let Some(n) = b.accepted_prediction {
        output_segments.push((
            tr!("llm_view.legend_pred_accepted"),
            n,
            success.opacity(0.65),
        ));
    }
    if let Some(n) = b.rejected_prediction {
        output_segments.push((tr!("llm_view.legend_pred_rejected"), n, danger));
    }

    let input_bar = render_stacked_bar(tr!("llm_view.dist_input_title"), &input_segments, cx);
    let output_bar = render_stacked_bar(tr!("llm_view.dist_output_title"), &output_segments, cx);
    let has_bars = input_bar.is_some() || output_bar.is_some();

    let summary_json = report.summary_json(tab.llm_parse_think_tags_cached);

    let left = h_flex().items_center().gap_1p5().child(dot(accent)).child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .child(tr!("llm_view.sec_usage")),
    );
    let right = Some(
        Clipboard::new("llm-copy-usage-json")
            .value(summary_json)
            .tooltip(tr!("llm_view.copy_usage_json"))
            .into_any_element(),
    );

    // Balanced 2x2 KPI grid stays symmetrical in narrow split panes and wide panes alike.
    let body = v_flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .gap_3()
        .child(
            v_flex()
                .flex_none()
                .w_full()
                .gap_2()
                .child(
                    h_flex()
                        .flex_none()
                        .w_full()
                        .gap_2()
                        .items_stretch()
                        .child(kpi_card(
                            "llm-kpi-total",
                            tr!("llm_view.kpi_total_tokens"),
                            total_val,
                            None,
                            tr!("llm_view.kpi_total_sub", input = in_str, output = out_str),
                            cx,
                        ))
                        .child(kpi_card(
                            "llm-kpi-cache",
                            tr!("llm_view.kpi_cache_rate"),
                            cache_val,
                            cache_tag,
                            cache_sub,
                            cx,
                        )),
                )
                .child(
                    h_flex()
                        .flex_none()
                        .w_full()
                        .gap_2()
                        .items_stretch()
                        .child(kpi_card(
                            "llm-kpi-latency",
                            tr!("llm_view.kpi_latency"),
                            latency_val,
                            None,
                            latency_sub,
                            cx,
                        ))
                        .child(kpi_card(
                            "llm-kpi-finish",
                            tr!("llm_view.kpi_finish"),
                            finish_val,
                            finish_tag,
                            finish_sub,
                            cx,
                        )),
                ),
        )
        .when(has_bars, |v| {
            v.child(
                v_flex()
                    .flex_none()
                    .w_full()
                    .p_3()
                    .gap_4()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(border)
                    .bg(cx.theme().secondary.opacity(0.08))
                    .when_some(input_bar, |card, bar| card.child(bar))
                    .when_some(output_bar, |card, bar| card.child(bar)),
            )
        });

    v_flex()
        .id("llm-card-usage")
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn, left, right, border, header_bg,
        ))
        .child(section_scroll_body(
            "llm-body-usage",
            &tab.llm_adv.content_scroll,
            tr!("llm_view.sec_usage"),
            body,
            cx,
        ))
        .into_any_element()
}

fn render_rate_limit_gauge(gauge: &RateLimitGauge, ix: usize, cx: &App) -> AnyElement {
    let success = cx.theme().success;
    let warning = cx.theme().warning;
    let danger = cx.theme().danger;
    let muted = cx.theme().muted_foreground;

    let ratio = gauge
        .limit
        .filter(|&l| l > 0)
        .map(|l| (gauge.remaining as f32 / l as f32).clamp(0.0, 1.0));
    let bar_color = match ratio {
        Some(r) if r < 0.15 => danger,
        Some(r) if r < 0.40 => warning,
        _ => success,
    };
    let val_display = match gauge.limit {
        Some(limit) => format!("{} / {}", format_u64(gauge.remaining), format_u64(limit)),
        None => format_u64(gauge.remaining),
    };

    v_flex()
        .id(("llm-rl-gauge", ix))
        .flex_none()
        .w_full()
        .p_2p5()
        .gap_1p5()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(cx.theme().border.opacity(0.8))
        .bg(cx.theme().secondary.opacity(0.1))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_xs()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(rate_limit_label(gauge.kind)),
                )
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(val_display),
                ),
        )
        .when_some(ratio, |v, r| {
            v.child(
                div()
                    .w_full()
                    .h(px(6.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(cx.theme().secondary.opacity(0.45))
                    .child(div().h_full().w(relative(r)).bg(bar_color)),
            )
        })
        .when_some(gauge.reset.clone(), |v, reset| {
            v.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(tr!("llm_view.rate_limit_reset", value = reset)),
            )
        })
        .into_any_element()
}

fn render_metadata_section(
    tab: &RequestTab,
    report: &LlmReport,
    expand_btn: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let border = cx.theme().border;
    let header_bg = cx.theme().secondary.opacity(0.16);
    let mut pairs: Vec<(SharedString, String)> = vec![(
        tr!("llm_view.meta_provider"),
        report.meta.provider.label().to_string(),
    )];
    if let Some(m) = &report.meta.model {
        pairs.push((tr!("llm_view.meta_model"), m.clone()));
    }
    if let Some(id) = &report.meta.response_id {
        pairs.push((tr!("llm_view.meta_response_id"), id.clone()));
    }
    if let Some(f) = &report.meta.finish_reason {
        pairs.push((tr!("llm_view.meta_finish_reason"), f.clone()));
    }
    if let Some(s) = &report.meta.stop_sequence {
        pairs.push((tr!("llm_view.meta_stop_sequence"), s.clone()));
    }
    if let Some(t) = &report.meta.service_tier {
        pairs.push((tr!("llm_view.meta_service_tier"), t.clone()));
    }
    if let Some(fp) = &report.meta.system_fingerprint {
        pairs.push((tr!("llm_view.meta_fingerprint"), fp.clone()));
    }
    if let Some(sf) = &report.meta.safety_summary {
        pairs.push((tr!("llm_view.meta_safety"), sf.clone()));
    }
    for (k, v) in &report.gateway.gateway_kv {
        pairs.push((SharedString::from(k.clone()), v.clone()));
    }
    let pair_count = pairs.len();

    let left = h_flex().items_center().gap_1p5().child(dot(muted)).child(
        div()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .child(tr!("llm_view.sec_meta")),
    );

    let body = v_flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .gap_4()
        .child(
            v_flex()
                .flex_none()
                .w_full()
                .rounded(cx.theme().radius_lg)
                .border_1()
                .border_color(border)
                .overflow_hidden()
                .child(
                    div()
                        .flex_none()
                        .px_3()
                        .py_1p5()
                        .border_b_1()
                        .border_color(border)
                        .bg(cx.theme().secondary.opacity(0.24))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(tr!("llm_view.meta_title")),
                )
                .children(pairs.into_iter().enumerate().map(|(ix, (k, v))| {
                    h_flex()
                        .id(("llm-meta-row", ix))
                        .flex_none()
                        .px_3()
                        .py_1p5()
                        .gap_3()
                        .items_start()
                        .when(ix % 2 == 1, |h| h.bg(cx.theme().secondary.opacity(0.08)))
                        .when(ix + 1 < pair_count, |h| {
                            h.border_b_1().border_color(border.opacity(0.5))
                        })
                        .text_xs()
                        .child(
                            div()
                                .w(relative(0.32))
                                .min_w(px(110.))
                                .max_w(px(180.))
                                .flex_none()
                                .text_color(muted)
                                .child(k),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .child(SelectableText::new(
                                    ("llm-meta-val", ix),
                                    SharedString::from(v),
                                )),
                        )
                })),
        )
        .child(
            v_flex()
                .flex_none()
                .w_full()
                .gap_2()
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(tr!("llm_view.rate_limits_title")),
                )
                .when(report.gateway.rate_limits.is_empty(), |v| {
                    v.child(
                        div()
                            .flex_none()
                            .p_3()
                            .rounded(cx.theme().radius_lg)
                            .border_1()
                            .border_color(border.opacity(0.7))
                            .text_xs()
                            .text_color(muted)
                            .child(tr!("llm_view.rate_limits_empty")),
                    )
                })
                .children(
                    report
                        .gateway
                        .rate_limits
                        .iter()
                        .enumerate()
                        .map(|(ix, g)| render_rate_limit_gauge(g, ix, cx)),
                ),
        );

    v_flex()
        .id("llm-card-meta")
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn, left, None, border, header_bg,
        ))
        .child(section_scroll_body(
            "llm-body-meta",
            &tab.llm_adv.content_scroll,
            tr!("llm_view.sec_meta"),
            body,
            cx,
        ))
        .into_any_element()
}

fn render_ledger_section(
    tab: &RequestTab,
    rows: &[getcat_core::llm::UsageLedgerRow],
    expand_btn: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let muted = cx.theme().muted_foreground;
    let success = cx.theme().success;
    let warning = cx.theme().warning;
    let border = cx.theme().border;
    let header_bg = cx.theme().secondary.opacity(0.16);
    let row_count = rows.len();

    let left = h_flex()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .child(dot(muted))
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .child(tr!("llm_view.ledger_title")),
        )
        .child(
            Tag::custom(muted, muted, muted)
                .outline()
                .xsmall()
                .child(row_count.to_string()),
        );

    // Two-line row layout keeps the full JSONPath readable and selectable even in narrow panes.
    let body = v_flex()
        .flex_none()
        .w_full()
        .min_w_0()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(border)
        .overflow_hidden()
        .children(rows.iter().enumerate().map(|(ix, row)| {
            let path_copy = row.json_path.to_string();
            let badge_color = if row.exact { success } else { warning };
            let badge_label = if row.exact {
                tr!("llm_view.tok_exact")
            } else {
                tr!("llm_view.tok_est")
            };
            v_flex()
                .id(("llm-ledger-row", ix))
                .flex_none()
                .w_full()
                .min_w_0()
                .px_3()
                .py_2()
                .gap_1()
                .when(ix % 2 == 1, |v| v.bg(cx.theme().secondary.opacity(0.08)))
                .when(ix + 1 < row_count, |v| {
                    v.border_b_1().border_color(border.opacity(0.5))
                })
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .text_xs()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(ledger_metric_label(row.kind)),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(row.value_display.clone()),
                                )
                                .child(
                                    Tag::custom(badge_color, badge_color, badge_color)
                                        .outline()
                                        .xsmall()
                                        .child(badge_label),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(muted)
                                .child(SelectableText::new(
                                    ("llm-ledger-path", ix),
                                    SharedString::from(row.json_path),
                                )),
                        )
                        .child(
                            Clipboard::new(("llm-copy-jsonpath", ix))
                                .value(path_copy)
                                .tooltip(tr!("llm_view.copy_jsonpath")),
                        ),
                )
        }));

    v_flex()
        .id("llm-card-ledger")
        .size_full()
        .min_h_0()
        .min_w_0()
        .child(section_header_bar(
            expand_btn, left, None, border, header_bg,
        ))
        .child(section_scroll_body(
            "llm-body-ledger",
            &tab.llm_adv.content_scroll,
            tr!("llm_view.sec_ledger"),
            body,
            cx,
        ))
        .into_any_element()
}

/// Filtered SSE event list plus optional LLM category chip bar.
pub struct FilteredSseEvents {
    pub filter_bar: Option<AnyElement>,
    pub rows: Arc<[(SharedString, SharedString)]>,
    pub longest: Option<usize>,
}

/// Renders SSE Events category filter chips (`All / Thinking / Tool Calls / Text / Usage & Meta`)
/// and returns the filtered rows + widest row index to pass to `render_sse_events`.
pub fn prepare_filtered_sse_events(
    sse: &SseView,
    active_filter: Option<SseEventCategory>,
    cx: &mut Context<RequestTab>,
) -> FilteredSseEvents {
    let total = sse.events.len();
    if !sse.report.has_any_llm_data() || total == 0 || sse.event_categories.len() != total {
        return FilteredSseEvents {
            filter_bar: None,
            rows: sse.events.clone(),
            longest: sse.longest_event,
        };
    }

    let mut thinking_n = 0usize;
    let mut tool_n = 0usize;
    let mut text_n = 0usize;
    let mut usage_n = 0usize;
    for cat in sse.event_categories.iter() {
        match cat {
            SseEventCategory::Thinking => thinking_n += 1,
            SseEventCategory::ToolCall => tool_n += 1,
            SseEventCategory::Text => text_n += 1,
            SseEventCategory::UsageMeta => usage_n += 1,
            SseEventCategory::Other => {}
        }
    }

    let chip = |id: &'static str,
                label: SharedString,
                target: Option<SseEventCategory>,
                cx: &mut Context<RequestTab>| {
        let selected = active_filter == target;
        Button::new(id)
            .ghost()
            .xsmall()
            .selected(selected)
            .label(label.clone())
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.set_llm_event_filter(target, cx);
            }))
    };

    let bar = h_flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap_1()
        .px_3()
        .py_1()
        .border_b_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary.opacity(0.18))
        .child(chip(
            "sse-ev-filter-all",
            tr!("llm_view.event_filter_all", count = total),
            None,
            cx,
        ))
        .when(thinking_n > 0, |h| {
            h.child(chip(
                "sse-ev-filter-thinking",
                SharedString::from(format!(
                    "{} ({thinking_n})",
                    tr!("llm_view.event_filter_thinking")
                )),
                Some(SseEventCategory::Thinking),
                cx,
            ))
        })
        .when(tool_n > 0, |h| {
            h.child(chip(
                "sse-ev-filter-tool",
                SharedString::from(format!("{} ({tool_n})", tr!("llm_view.event_filter_tool"))),
                Some(SseEventCategory::ToolCall),
                cx,
            ))
        })
        .when(text_n > 0, |h| {
            h.child(chip(
                "sse-ev-filter-text",
                SharedString::from(format!("{} ({text_n})", tr!("llm_view.event_filter_text"))),
                Some(SseEventCategory::Text),
                cx,
            ))
        })
        .when(usage_n > 0, |h| {
            h.child(chip(
                "sse-ev-filter-usage",
                SharedString::from(format!(
                    "{} ({usage_n})",
                    tr!("llm_view.event_filter_usage")
                )),
                Some(SseEventCategory::UsageMeta),
                cx,
            ))
        })
        .into_any_element();

    let Some(wanted) = active_filter else {
        return FilteredSseEvents {
            filter_bar: Some(bar),
            rows: sse.events.clone(),
            longest: sse.longest_event,
        };
    };

    let filtered: Arc<[(SharedString, SharedString)]> = sse
        .events
        .iter()
        .zip(sse.event_categories.iter())
        .filter(|(_, cat)| **cat == wanted)
        .map(|(row, _)| row.clone())
        .collect();
    let longest = filtered
        .iter()
        .enumerate()
        .max_by_key(|(_, (_, data))| data.len().min(getcat_core::body::text::MAX_LINE_CHARS * 4))
        .map(|(ix, _)| ix);

    FilteredSseEvents {
        filter_bar: Some(bar),
        rows: filtered,
        longest,
    }
}
