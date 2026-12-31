use super::*;

fn sse(lines: &[&str]) -> Vec<u8> {
    lines
        .iter()
        .map(|d| format!("data: {d}\n\n"))
        .collect::<String>()
        .into_bytes()
}

#[test]
fn metrics_from_openai_stream() {
    let mut m = MetricsBuilder::new();
    // First chunk only carries `role` and must not count as TTFT.
    m.push_chunk(
        &sse(&[r#"{"choices":[{"delta":{"role":"assistant"}}]}"#]),
        50,
    );
    m.push_chunk(&sse(&[r#"{"choices":[{"delta":{"content":"Hel"}}]}"#]), 120);
    // Event split across chunk boundaries.
    let tail = sse(&[
        r#"{"choices":[{"delta":{"content":"lo"}}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":30}}"#,
        "[DONE]",
    ]);
    let (a, b) = tail.split_at(20);
    m.push_chunk(a, 300);
    m.push_chunk(b, 1120);
    let metrics = m.finish(1120, None);
    assert_eq!(metrics.text, "Hello");
    assert!(metrics.reasoning.is_empty());
    assert_eq!(metrics.ttft_ms, Some(120));
    assert_eq!(metrics.first_answer_ms, Some(120));
    assert_eq!(metrics.duration_ms, 1120);
    assert_eq!(metrics.input_tokens, Some(12));
    assert_eq!(metrics.output_tokens, Some(30));
    assert_eq!(metrics.reasoning_tokens, None);
    // 30 tokens generated over a 1000 ms generation window.
    assert_eq!(metrics.tokens_per_s(), Some(30.0));
}

#[test]
fn metrics_from_anthropic_json() {
    let body = br#"{"type":"message","content":[
        {"type":"thinking","thinking":"hmm"},
        {"type":"text","text":"Hi "},
        {"type":"text","text":"there"}
    ],"usage":{"input_tokens":7,"output_tokens":4}}"#;
    let metrics = MetricsBuilder::new().finish(2000, Some(body));
    assert_eq!(metrics.text, "Hi there");
    assert_eq!(metrics.reasoning, "hmm");
    assert_eq!(metrics.ttft_ms, None);
    assert_eq!(metrics.first_answer_ms, None);
    assert_eq!(metrics.input_tokens, Some(7));
    assert_eq!(metrics.output_tokens, Some(4));
    assert_eq!(metrics.tokens_per_s(), Some(2.0));
}

#[test]
fn metrics_from_anthropic_thinking_stream() {
    let mut m = MetricsBuilder::new();
    m.push_chunk(
        &sse(&[
            r#"{"type":"message_start","message":{"usage":{"input_tokens":15,"output_tokens":1}}}"#,
        ]),
        30,
    );
    m.push_chunk(
        &sse(&[
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"Checking "}}"#,
        ]),
        100,
    );
    assert_eq!(m.ttft_ms(), Some(100));
    assert_eq!(m.first_answer_ms(), None);
    assert_eq!(m.reasoning(), "Checking ");
    m.push_chunk(
        &sse(&[
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"facts."}}"#,
        ]),
        200,
    );
    m.push_chunk(
        &sse(&[
            r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Answer!"}}"#,
            r#"{"type":"message_delta","usage":{"output_tokens":20}}"#,
        ]),
        400,
    );
    let metrics = m.finish(1100, None);
    assert_eq!(metrics.reasoning, "Checking facts.");
    assert_eq!(metrics.text, "Answer!");
    assert_eq!(metrics.ttft_ms, Some(100));
    assert_eq!(metrics.first_answer_ms, Some(400));
    assert_eq!(metrics.input_tokens, Some(15));
    assert_eq!(metrics.output_tokens, Some(20));
    // 20 tokens across 1000 ms (1100 - 100).
    assert_eq!(metrics.tokens_per_s(), Some(20.0));
}

#[test]
fn metrics_from_deepseek_reasoning_stream_and_json() {
    let mut m = MetricsBuilder::new();
    m.push_chunk(
        &sse(&[r#"{"choices":[{"delta":{"reasoning_content":"Think 1."}}]}"#]),
        80,
    );
    m.push_chunk(
        &sse(&[
            r#"{"choices":[{"delta":{"content":"Result"}}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":11,"completion_tokens":25,"completion_tokens_details":{"reasoning_tokens":18}}}"#,
            "[DONE]",
        ]),
        380,
    );
    let metrics = m.finish(1080, None);
    assert_eq!(metrics.reasoning, "Think 1.");
    assert_eq!(metrics.text, "Result");
    assert_eq!(metrics.ttft_ms, Some(80));
    assert_eq!(metrics.first_answer_ms, Some(380));
    assert_eq!(metrics.input_tokens, Some(11));
    assert_eq!(metrics.output_tokens, Some(25));
    assert_eq!(metrics.reasoning_tokens, Some(18));

    let body = br#"{"choices":[{"message":{"role":"assistant","reasoning_content":"Step A","content":"Done"}}],
        "usage":{"prompt_tokens":6,"completion_tokens":14,"completion_tokens_details":{"reasoning_tokens":10}}}"#;
    let non_stream = MetricsBuilder::new().finish(500, Some(body));
    assert_eq!(non_stream.reasoning, "Step A");
    assert_eq!(non_stream.text, "Done");
    assert_eq!(non_stream.input_tokens, Some(6));
    assert_eq!(non_stream.output_tokens, Some(14));
    assert_eq!(non_stream.reasoning_tokens, Some(10));
    assert_eq!(
        non_stream.display_markdown(),
        "> **Thinking**\n>\n> Step A\n\nDone"
    );
}

#[test]
fn metrics_from_thinking_only_stream() {
    let mut m = MetricsBuilder::new();
    m.push_chunk(
        &sse(&[
            r#"{"candidates":[{"content":{"parts":[{"text":"Still thinking","thought":true}]}}],"usageMetadata":{"promptTokenCount":10,"thoughtsTokenCount":50}}"#,
        ]),
        100,
    );
    let metrics = m.finish(1100, None);
    assert!(metrics.text.is_empty());
    assert_eq!(metrics.reasoning, "Still thinking");
    assert_eq!(metrics.ttft_ms, Some(100));
    assert_eq!(metrics.first_answer_ms, None);
    assert_eq!(metrics.input_tokens, Some(10));
    assert_eq!(metrics.output_tokens, None);
    assert_eq!(metrics.reasoning_tokens, Some(50));
    // Falls back to reasoning_tokens when no answer output_tokens were emitted.
    assert_eq!(metrics.tokens_per_s(), Some(50.0));
}

#[test]
fn metrics_from_gemini_stream_and_json() {
    let mut m = MetricsBuilder::new();
    m.push_chunk(
        &sse(&[
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Step 1","thought":true}]}}]}"#,
        ]),
        90,
    );
    m.push_chunk(
        &sse(&[
            r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Hello "},{"text":"world"}]}}],"usageMetadata":{"promptTokenCount":20,"candidatesTokenCount":15,"thoughtsTokenCount":60}}"#,
        ]),
        290,
    );
    let streamed = m.finish(1090, None);
    assert_eq!(streamed.reasoning, "Step 1");
    assert_eq!(streamed.text, "Hello world");
    assert_eq!(streamed.ttft_ms, Some(90));
    assert_eq!(streamed.first_answer_ms, Some(290));
    assert_eq!(streamed.input_tokens, Some(20));
    assert_eq!(streamed.output_tokens, Some(15));
    assert_eq!(streamed.reasoning_tokens, Some(60));
    assert_eq!(streamed.tokens_per_s(), Some(15.0));

    // Non-streaming Gemini generateContent JSON.
    let body = br#"{"candidates":[{"content":{"role":"model","parts":[
        {"text":"Drafting answer","thought":true},
        {"text":"42"}
    ]}}],"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":8,"thoughtsTokenCount":33}}"#;
    let non_stream = MetricsBuilder::new().finish(400, Some(body));
    assert_eq!(non_stream.reasoning, "Drafting answer");
    assert_eq!(non_stream.text, "42");
    assert_eq!(non_stream.ttft_ms, None);
    assert_eq!(non_stream.first_answer_ms, None);
    assert_eq!(non_stream.input_tokens, Some(12));
    assert_eq!(non_stream.output_tokens, Some(8));
    assert_eq!(non_stream.reasoning_tokens, Some(33));

    // Gemini JSON-array streaming response (`streamGenerateContent` without `alt=sse`).
    let array_body = br#"[
        {"candidates":[{"content":{"parts":[{"text":"Hmm","thought":true}]}}]},
        {"candidates":[{"content":{"parts":[{"text":"OK"}]}}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2,"thoughtsTokenCount":4}}
    ]"#;
    let from_array = MetricsBuilder::new().finish(200, Some(array_body));
    assert_eq!(from_array.reasoning, "Hmm");
    assert_eq!(from_array.text, "OK");
    assert_eq!(from_array.input_tokens, Some(5));
    assert_eq!(from_array.output_tokens, Some(2));
    assert_eq!(from_array.reasoning_tokens, Some(4));
}

#[test]
fn metrics_from_gemini_interactions_stream_and_json() {
    // Stream with thought_summary -> ttft_ms anchored to thought_summary, first_answer_ms to text.
    let mut m = MetricsBuilder::new();
    m.push_chunk(
        &sse(&[
            r#"{"interaction":{"id":"v1_abc","status":"in_progress","object":"interaction","model":"gemini-4-hydrogen"},"event_type":"interaction.created"}"#,
            r#"{"index":0,"step":{"type":"thought"},"event_type":"step.start"}"#,
        ]),
        40,
    );
    assert_eq!(m.ttft_ms(), None);
    m.push_chunk(
        &sse(&[
            r#"{"index":0,"delta":{"type":"thought_summary","content":{"type":"text","text":"Thinking..."}},"event_type":"step.delta"}"#,
            r#"{"index":0,"delta":{"type":"thought_signature","signature":"EvEF..."},"event_type":"step.delta"}"#,
        ]),
        100,
    );
    assert_eq!(m.ttft_ms(), Some(100));
    assert_eq!(m.first_answer_ms(), None);
    m.push_chunk(
        &sse(&[
            r#"{"index":1,"step":{"type":"model_output"},"event_type":"step.start"}"#,
            r#"{"index":1,"delta":{"type":"text","text":"HTTP 429 "},"event_type":"step.delta"}"#,
        ]),
        300,
    );
    m.push_chunk(
        &sse(&[
            r#"{"index":1,"delta":{"type":"text","text":"Too Many Requests."},"event_type":"step.delta"}"#,
            r#"{"interaction":{"id":"v1_abc","status":"completed","usage":{"total_input_tokens":11,"total_output_tokens":20,"total_thought_tokens":45,"total_tokens":76}},"event_type":"interaction.completed"}"#,
            "[DONE]",
        ]),
        1100,
    );
    let streamed = m.finish(1100, None);
    assert_eq!(streamed.reasoning, "Thinking...");
    assert_eq!(streamed.text, "HTTP 429 Too Many Requests.");
    assert_eq!(streamed.ttft_ms, Some(100));
    assert_eq!(streamed.first_answer_ms, Some(300));
    assert_eq!(streamed.input_tokens, Some(11));
    assert_eq!(streamed.output_tokens, Some(20));
    assert_eq!(streamed.reasoning_tokens, Some(45));
    // 20 output tokens over 1000 ms (1100 - 100).
    assert_eq!(streamed.tokens_per_s(), Some(20.0));

    // Stream with only thought_signature before text -> ttft_ms must wait for the first text delta.
    let mut sig_only = MetricsBuilder::new();
    sig_only.push_chunk(
        &sse(&[
            r#"{"index":0,"delta":{"type":"thought_signature","signature":"EvEF..."},"event_type":"step.delta"}"#,
        ]),
        80,
    );
    assert_eq!(sig_only.ttft_ms(), None);
    sig_only.push_chunk(
        &sse(&[r#"{"index":1,"delta":{"type":"text","text":"Answer"},"event_type":"step.delta"}"#]),
        220,
    );
    let sig_metrics = sig_only.finish(500, None);
    assert_eq!(sig_metrics.ttft_ms, Some(220));
    assert_eq!(sig_metrics.first_answer_ms, Some(220));
    assert_eq!(sig_metrics.text, "Answer");
    assert!(sig_metrics.reasoning.is_empty());

    // Non-streaming Gemini Interactions JSON response.
    let body = br#"{
        "id": "v1_abc",
        "object": "interaction",
        "model": "gemini-4-hydrogen",
        "status": "completed",
        "steps": [
            {
                "type": "thought",
                "summary": [{ "type": "text", "text": "Checking RFC 6585." }],
                "signature": "sig..."
            },
            {
                "type": "function_call",
                "id": "fc_1",
                "name": "lookup",
                "arguments": { "code": 429 }
            },
            {
                "type": "model_output",
                "content": [
                    { "type": "text", "text": "HTTP 429 indicates " },
                    { "type": "text", "text": "rate limiting." }
                ]
            }
        ],
        "usage": {
            "total_input_tokens": 14,
            "total_output_tokens": 18,
            "total_thought_tokens": 35,
            "total_tokens": 67
        }
    }"#;
    let non_stream = MetricsBuilder::new().finish(400, Some(body));
    assert_eq!(non_stream.reasoning, "Checking RFC 6585.");
    assert_eq!(non_stream.text, "HTTP 429 indicates rate limiting.");
    assert_eq!(non_stream.ttft_ms, None);
    assert_eq!(non_stream.first_answer_ms, None);
    assert_eq!(non_stream.input_tokens, Some(14));
    assert_eq!(non_stream.output_tokens, Some(18));
    assert_eq!(non_stream.reasoning_tokens, Some(35));
}

#[test]
fn metrics_from_ollama_ndjson_stream_and_json() {
    // Streaming NDJSON via `push_chunk` (`/api/chat` with `message.thinking` + `message.content`).
    let mut m = MetricsBuilder::new();
    m.push_chunk(
        br#"{"model":"qwen3","message":{"role":"assistant","content":"","thinking":"Thinking"},"done":false}
"#,
        70,
    );
    let rest = concat!(
        r#"{"model":"qwen3","message":{"role":"assistant","content":"Hel"},"done":false}"#,
        "\n",
        r#"{"model":"qwen3","message":{"role":"assistant","content":"lo"},"done":true,"prompt_eval_count":16,"eval_count":10}"#,
    );
    let (a, b) = rest.as_bytes().split_at(40);
    m.push_chunk(a, 150);
    m.push_chunk(b, 1070);
    let chat_stream = m.finish(1070, None);
    assert_eq!(chat_stream.reasoning, "Thinking");
    assert_eq!(chat_stream.text, "Hello");
    assert_eq!(chat_stream.ttft_ms, Some(70));
    assert_eq!(chat_stream.first_answer_ms, Some(1070));
    assert_eq!(chat_stream.input_tokens, Some(16));
    assert_eq!(chat_stream.output_tokens, Some(10));
    assert_eq!(chat_stream.tokens_per_s(), Some(10.0));

    // Multi-line NDJSON passed directly to `finish` (`/api/generate`).
    let gen_ndjson = concat!(
        r#"{"model":"llama3","response":"The ","done":false}"#,
        "\n",
        r#"{"model":"llama3","response":"sky","done":true,"prompt_eval_count":9,"eval_count":6}"#,
        "\n",
    );
    let gen_metrics = MetricsBuilder::new().finish(300, Some(gen_ndjson.as_bytes()));
    assert_eq!(gen_metrics.text, "The sky");
    assert_eq!(gen_metrics.input_tokens, Some(9));
    assert_eq!(gen_metrics.output_tokens, Some(6));
    assert_eq!(gen_metrics.tokens_per_s(), Some(20.0));

    // Non-streaming Ollama JSON (`"stream": false`).
    let chat_json = br#"{"model":"qwen3","message":{"role":"assistant","content":"Yes","thinking":"Checked"},"done":true,"prompt_eval_count":12,"eval_count":4}"#;
    let non_stream = MetricsBuilder::new().finish(500, Some(chat_json));
    assert_eq!(non_stream.text, "Yes");
    assert_eq!(non_stream.reasoning, "Checked");
    assert_eq!(non_stream.input_tokens, Some(12));
    assert_eq!(non_stream.output_tokens, Some(4));

    let gen_json = br#"{"model":"llama3","response":"Plain","done":true,"prompt_eval_count":3,"eval_count":1}"#;
    let non_stream_gen = MetricsBuilder::new().finish(250, Some(gen_json));
    assert_eq!(non_stream_gen.text, "Plain");
    assert_eq!(non_stream_gen.input_tokens, Some(3));
    assert_eq!(non_stream_gen.output_tokens, Some(1));
}

#[test]
fn metrics_from_openai_and_responses_json() {
    let chat = br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],
        "usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
    let m = MetricsBuilder::new().finish(100, Some(chat));
    assert_eq!(m.text, "ok");
    assert_eq!((m.input_tokens, m.output_tokens), (Some(3), Some(1)));

    let responses = br#"{"output":[{"type":"reasoning","summary":[{"type":"summary_text","text":"Brief thought"}]},
        {"type":"message","content":[{"type":"output_text","text":"yes"}]}],
        "usage":{"input_tokens":5,"output_tokens":2,"output_tokens_details":{"reasoning_tokens":9}}}"#;
    let m = MetricsBuilder::new().finish(100, Some(responses));
    assert_eq!(m.text, "yes");
    assert_eq!(m.reasoning, "Brief thought");
    assert_eq!(
        (m.input_tokens, m.output_tokens, m.reasoning_tokens),
        (Some(5), Some(2), Some(9))
    );

    // Unrecognized JSON or non-JSON bodies still record duration without text or usage.
    let m = MetricsBuilder::new().finish(100, Some(b"<html>"));
    assert!(m.text.is_empty());
    assert!(m.reasoning.is_empty());
    assert_eq!(m.output_tokens, None);
    assert_eq!(m.tokens_per_s(), None);
    assert_eq!(m.duration_ms, 100);
}

#[test]
fn cost_estimate() {
    let m = Metrics {
        input_tokens: Some(1_000),
        output_tokens: Some(2_000),
        ..Default::default()
    };
    // $3 / 1M input + $15 / 1M output
    let c = cost(&m, 3.0, 15.0).unwrap();
    assert!((c - 0.033).abs() < 1e-9, "{c}");
    // Cannot estimate when both token counts are missing.
    assert_eq!(cost(&Metrics::default(), 3.0, 15.0), None);
    // Missing input defaults to 0 when output tokens are present.
    let m = Metrics {
        output_tokens: Some(1_000_000),
        ..Default::default()
    };
    assert_eq!(cost(&m, 3.0, 15.0), Some(15.0));
}

#[test]
fn tokens_per_s_guards_zero_duration() {
    let m = Metrics {
        output_tokens: Some(10),
        duration_ms: 0,
        ..Default::default()
    };
    assert_eq!(m.tokens_per_s(), None);
    let m = Metrics {
        output_tokens: Some(10),
        ttft_ms: Some(500),
        duration_ms: 500,
        ..Default::default()
    };
    // Immediate completion after first token: 0 ms generation window falls back to total duration.
    assert_eq!(m.tokens_per_s(), Some(20.0));
}

#[test]
fn prompt_overlay_escapes_for_json_bodies() {
    use crate::model::{BodyKind, RawFormat};
    let prompt = "say \"hi\"\nnow \\ done";
    let json = BodyKind::Raw {
        format: RawFormat::Json,
        text: r#"{"content":"{{prompt}}"}"#.into(),
    };
    let v = prompt_overlay(&json, prompt);
    assert_eq!(v.key, PROMPT_VAR);
    assert_eq!(v.value, r#"say \"hi\"\nnow \\ done"#);
    // Expanded payload must remain valid JSON whose content equals the original prompt.
    let body = r#"{"content":"{{prompt}}"}"#.replace("{{prompt}}", &v.value);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["content"], prompt);
    // GraphQL query/variables also sit inside JSON string literals.
    let gql = BodyKind::GraphQl {
        query: String::new(),
        variables: String::new(),
        operation_name: String::new(),
    };
    assert_eq!(prompt_overlay(&gql, prompt).value, v.value);
    // Plain-text bodies insert the prompt verbatim.
    let text = BodyKind::Raw {
        format: RawFormat::Text,
        text: "{{prompt}}".into(),
    };
    assert_eq!(prompt_overlay(&text, prompt).value, prompt);
}

#[test]
fn inspector_assembles_openai_stream_with_reasoning_tools_logprobs_and_truncation() {
    use std::time::Duration;

    let raw = sse(&[
        r#"{"id":"chatcmpl-1","model":"deepseek-reasoner","service_tier":"default","system_fingerprint":"fp_1","choices":[{"delta":{"reasoning_content":"Plan step."}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"get_weather","arguments":"{\"city\":"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Tokyo\"}"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_2","type":"function","function":{"name":"apply_patch","arguments":"{\"sql\":\"ALTER TABLE"}}]}}]}"#,
        r#"{"choices":[{"delta":{"content":"Partial answer"},"logprobs":{"content":[{"token":"Partial","logprob":-0.05,"top_logprobs":[{"token":"Partial","logprob":-0.05},{"token":"Full","logprob":-3.2}]}]}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":1000,"prompt_cache_hit_tokens":400,"prompt_cache_miss_tokens":600,"completion_tokens":500,"completion_tokens_details":{"reasoning_tokens":300}}}"#,
        "[DONE]",
    ]);

    let events = crate::sse::parse_all(&raw);
    let mut stream = crate::sse::LlmStream::new();
    for ev in &events {
        stream.push_delta(ev);
    }
    let headers = vec![
        ("x-ratelimit-limit-requests".into(), "500".into()),
        ("x-ratelimit-remaining-requests".into(), "480".into()),
        ("x-ratelimit-reset-requests".into(), "12s".into()),
        ("x-ratelimit-limit-tokens".into(), "80000".into()),
        ("x-ratelimit-remaining-tokens".into(), "6000".into()),
        ("x-request-id".into(), "req_abc".into()),
    ];
    let report =
        LlmReport::from_stream(stream, &headers, events.len(), Duration::from_millis(2500))
            .with_live_timings(
                Some(Duration::from_millis(200)),
                Some(Duration::from_millis(200)),
                Some(Duration::from_millis(1500)),
            );

    assert_eq!(report.meta.provider, LlmProvider::OpenAiChat);
    assert_eq!(report.meta.model.as_deref(), Some("deepseek-reasoner"));
    assert_eq!(report.meta.response_id.as_deref(), Some("chatcmpl-1"));
    assert_eq!(report.meta.system_fingerprint.as_deref(), Some("fp_1"));
    assert!(report.is_truncated_finish());
    assert!(report.has_invalid_tool_json());
    assert!(report.has_warning());
    assert_eq!(report.tool_calls.len(), 2);
    assert!(report.tool_calls[0].json_valid);
    assert_eq!(
        report.tool_calls[0].argument_pairs,
        vec![("city".into(), "Tokyo".into())]
    );
    assert!(!report.tool_calls[1].json_valid);
    assert!(report.tool_calls[1].json_error.is_some());
    assert_eq!(report.logprobs.len(), 1);
    assert!(report.logprobs[0].prob_pct > 90.0);
    assert_eq!(report.gateway.rate_limits.len(), 2);
    assert_eq!(
        report.gateway.gateway_kv[0],
        ("x-request-id".into(), "req_abc".into())
    );
    assert_eq!(
        report.thinking_duration(),
        Some(Duration::from_millis(1300))
    );

    let proj = report.project(true);
    assert_eq!(proj.thinking.as_deref(), Some("Plan step."));
    assert_eq!(proj.answer, "Partial answer");
    assert_eq!(proj.breakdown.input_total, Some(1000));
    assert_eq!(proj.breakdown.input_uncached, Some(600));
    assert_eq!(proj.breakdown.cache_read, Some(400));
    assert_eq!(proj.breakdown.cache_hit_rate_pct, Some(40.0));
    assert_eq!(
        proj.breakdown.thinking,
        Some(TokenCount {
            tokens: 300,
            exact: true
        })
    );
    // Remaining 200 output tokens must reconcile across the 2 tool calls + answer.
    let tool_sum = proj.breakdown.tool_calls_total.unwrap().tokens;
    let ans_tok = proj.breakdown.answer.unwrap().tokens;
    assert_eq!(300 + tool_sum + ans_tok, 500);
    assert!(!proj.breakdown.tool_calls_total.unwrap().exact);
    assert!(!proj.breakdown.answer.unwrap().exact);
    assert!(!report.ledger_rows(&proj.breakdown).is_empty());
}

#[test]
fn inspector_handles_anthropic_cache_normalization_redacted_thinking_and_server_tools() {
    use std::time::Duration;

    let body = br#"{
        "id": "msg_123",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-6",
        "stop_reason": "end_turn",
        "content": [
            {"type": "thinking", "thinking": "Step A", "signature": "sig_xyz"},
            {"type": "redacted_thinking", "data": "encrypted"},
            {"type": "server_tool_use", "id": "srv_1", "name": "web_search", "input": {"query": "rust gpui"}},
            {"type": "web_search_tool_result", "tool_use_id": "srv_1", "content": [{"type": "web_search_result", "title": "GPUI"}]},
            {"type": "text", "text": "Done.", "citations": [{"title": "GPUI Docs", "url": "https://gpui.rs", "cited_text": "native GPU UI"}]}
        ],
        "usage": {
            "input_tokens": 600,
            "cache_read_input_tokens": 2000,
            "cache_creation_input_tokens": 400,
            "output_tokens": 350
        }
    }"#;
    let headers = vec![
        (
            "anthropic-ratelimit-input-tokens-limit".into(),
            "80000".into(),
        ),
        (
            "anthropic-ratelimit-input-tokens-remaining".into(),
            "76000".into(),
        ),
        (
            "anthropic-ratelimit-input-tokens-reset".into(),
            "2026-12-31T14:00:00Z".into(),
        ),
    ];
    let report = inspect_json_response(body, &headers, Duration::from_secs(2)).unwrap();
    assert_eq!(report.meta.provider, LlmProvider::Anthropic);
    assert_eq!(report.thinking_signature.as_deref(), Some("sig_xyz"));
    assert_eq!(report.redacted_thinking_count, 1);
    assert_eq!(report.tool_calls.len(), 1);
    assert_eq!(
        report.tool_calls[0].server_result.as_deref(),
        Some("1 item(s)")
    );
    assert_eq!(report.citations.len(), 1);
    assert_eq!(report.gateway.rate_limits.len(), 1);

    // Anthropic input_tokens excludes cache_read and cache_creation -> normalized total is 3000.
    let proj = report.project(true);
    assert_eq!(proj.breakdown.input_total, Some(3000));
    assert_eq!(proj.breakdown.input_uncached, Some(600));
    assert_eq!(proj.breakdown.cache_read, Some(2000));
    assert_eq!(proj.breakdown.cache_write, Some(400));
    let sum = proj.breakdown.thinking.unwrap().tokens
        + proj.breakdown.tool_calls_total.unwrap().tokens
        + proj.breakdown.answer.unwrap().tokens;
    assert_eq!(sum, 350);
}

#[test]
fn inspector_handles_gemini_thoughts_grounding_and_rejects_plain_rest_json() {
    use std::time::Duration;

    let gemini = br#"{
        "modelVersion": "gemini-2.5-pro",
        "candidates": [{
            "finishReason": "STOP",
            "content": {
                "role": "model",
                "parts": [
                    {"text": "Deep thought", "thought": true, "thoughtSignature": "gsig"},
                    {"functionCall": {"id": "fc1", "name": "lookup", "args": {"k": "v"}}},
                    {"text": "Final answer"}
                ]
            },
            "groundingMetadata": {
                "groundingChunks": [{"web": {"uri": "https://ai.google.dev", "title": "Google AI"}}]
            }
        }],
        "usageMetadata": {
            "promptTokenCount": 100,
            "candidatesTokenCount": 40,
            "thoughtsTokenCount": 60,
            "cachedContentTokenCount": 50,
            "totalTokenCount": 200
        }
    }"#;
    let report = inspect_json_response(gemini, &[], Duration::from_secs(1)).unwrap();
    assert_eq!(report.meta.provider, LlmProvider::Gemini);
    assert_eq!(report.thinking_signature.as_deref(), Some("gsig"));
    assert_eq!(report.citations.len(), 1);
    let proj = report.project(true);
    // Gemini totalTokenCount (200) == prompt (100) + candidates (40) + thoughts (60) => output_total == 100.
    assert_eq!(proj.breakdown.output_total, Some(100));
    assert_eq!(
        proj.breakdown.thinking,
        Some(TokenCount {
            tokens: 60,
            exact: true
        })
    );
    assert_eq!(proj.breakdown.cache_hit_rate_pct, Some(50.0));

    // Ordinary REST JSON must never be misclassified as an LLM response.
    for plain in [
        br#"{"a":1}"#.as_slice(),
        br#"{"message":"not found","status":404}"#.as_slice(),
        br#"[{"id":1,"content":"hello"}]"#.as_slice(),
        br#"{"choices":[{"id":1}]}"#.as_slice(),
    ] {
        assert!(
            inspect_json_response(plain, &[], Duration::from_millis(50)).is_none(),
            "plain JSON must not match LLM schema: {}",
            String::from_utf8_lossy(plain)
        );
    }
}

#[test]
fn split_think_tags_handles_closed_and_streaming_unclosed_blocks() {
    assert_eq!(
        split_think_tags("<think>step 1\nstep 2</think>\n\nFinal reply"),
        (Some("step 1\nstep 2"), "Final reply")
    );
    assert_eq!(
        split_think_tags("  <THINK>still thinking..."),
        (Some("still thinking..."), "")
    );
    assert_eq!(split_think_tags("Normal answer"), (None, "Normal answer"));
}

#[test]
fn deepseek_wire_formats_responses_reasoning_anthropic_thinking_tokens_sse_classify_and_headers() {
    use crate::sse::{SseEventCategory, classify_sse_event};
    use std::time::Duration;

    // 1. OpenAI Responses non-streaming JSON with `output[].content[].type == "reasoning_text"`.
    let responses_json = br#"{
        "id": "resp_ds_1",
        "object": "response",
        "model": "deepseek-flash",
        "status": "completed",
        "service_tier": "default",
        "output": [
            {
                "type": "reasoning",
                "status": "completed",
                "content": [{"type": "reasoning_text", "text": "Think step A."}],
                "summary": []
            },
            {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "Final reply."}]
            }
        ],
        "usage": {
            "input_tokens": 20,
            "output_tokens": 12,
            "total_tokens": 32,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens_details": {"reasoning_tokens": 7, "safety_tokens": 0}
        }
    }"#;
    let headers = vec![
        ("x-ds-request-id".into(), "ds-req-1".into()),
        ("x-ds-trace-id".into(), "ds-trace-1".into()),
    ];
    let resp_report = inspect_json_response(responses_json, &headers, Duration::from_secs(1))
        .expect("responses json");
    assert_eq!(resp_report.meta.provider, LlmProvider::OpenAiResponses);
    assert_eq!(resp_report.reasoning, "Think step A.");
    assert_eq!(resp_report.text, "Final reply.");
    assert_eq!(resp_report.gateway.gateway_kv.len(), 2);
    assert_eq!(
        resp_report.gateway.gateway_kv[0],
        ("x-ds-request-id".into(), "ds-req-1".into())
    );
    assert_eq!(
        resp_report.gateway.gateway_kv[1],
        ("x-ds-trace-id".into(), "ds-trace-1".into())
    );

    // 2. Anthropic JSON with `usage.output_tokens_details.thinking_tokens` & `usage.service_tier`.
    let anthropic_json = br#"{
        "id": "msg_ds_1",
        "type": "message",
        "role": "assistant",
        "model": "deepseek-flash",
        "stop_reason": "end_turn",
        "content": [
            {"type": "thinking", "thinking": "Plan first."},
            {"type": "text", "text": "Hi!"}
        ],
        "usage": {
            "input_tokens": 41,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0,
            "output_tokens": 10,
            "service_tier": "standard",
            "output_tokens_details": {"thinking_tokens": 8, "safety_tokens": 0}
        }
    }"#;
    let ant_report =
        inspect_json_response(anthropic_json, &headers, Duration::from_secs(1)).unwrap();
    assert_eq!(ant_report.meta.provider, LlmProvider::Anthropic);
    assert_eq!(ant_report.meta.service_tier.as_deref(), Some("standard"));
    let ant_proj = ant_report.project(true);
    assert_eq!(
        ant_proj.breakdown.thinking,
        Some(TokenCount {
            tokens: 8,
            exact: true
        })
    );
    assert_eq!(
        ant_proj.breakdown.answer,
        Some(TokenCount {
            tokens: 2,
            exact: true
        })
    );
    let ant_ledger = ant_report.ledger_rows(&ant_proj.breakdown);
    let think_row = ant_ledger
        .iter()
        .find(|r| r.kind == LedgerMetricKind::ThinkingTokens)
        .expect("thinking ledger row");
    assert!(think_row.exact);
    assert_eq!(
        think_row.json_path,
        "$.usage.output_tokens_details.thinking_tokens"
    );

    // 3. Anthropic SSE `message_delta` with `output_tokens_details.thinking_tokens` & `usage.service_tier`.
    let raw_ant_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_ds_2\",\"model\":\"deepseek-flash\",\"usage\":{\"input_tokens\":41,\"output_tokens\":0,\"service_tier\":\"standard\"}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Hmm\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Ok\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":10,\"service_tier\":\"standard\",\"output_tokens_details\":{\"thinking_tokens\":8,\"safety_tokens\":0}}}\n\n",
    );
    let ant_events = crate::sse::parse_all(raw_ant_sse.as_bytes());
    let mut stream = crate::sse::LlmStream::new();
    for ev in &ant_events {
        stream.push_delta(ev);
    }
    let sse_report = LlmReport::from_stream(
        stream,
        &headers,
        ant_events.len(),
        Duration::from_millis(50),
    );
    assert_eq!(sse_report.meta.service_tier.as_deref(), Some("standard"));
    let sse_proj = sse_report.project(true);
    assert_eq!(
        sse_proj.breakdown.thinking,
        Some(TokenCount {
            tokens: 8,
            exact: true
        })
    );
    let sse_ledger = sse_report.ledger_rows(&sse_proj.breakdown);
    assert_eq!(
        sse_ledger
            .iter()
            .find(|r| r.kind == LedgerMetricKind::ThinkingTokens)
            .map(|r| (r.exact, r.json_path)),
        Some((true, "$.usage.output_tokens_details.thinking_tokens"))
    );

    // 4. `classify_sse_event` ignores `"reasoning_content":null` and `"reasoning_content":""`.
    assert_eq!(
        classify_sse_event(
            None,
            r#"{"choices":[{"delta":{"content":"Hi","reasoning_content":null}}]}"#
        ),
        SseEventCategory::Text
    );
    assert_eq!(
        classify_sse_event(
            None,
            r#"{"choices":[{"delta":{"role":"assistant","reasoning_content":""}}]}"#
        ),
        SseEventCategory::Other
    );
    assert_eq!(
        classify_sse_event(
            None,
            r#"{"choices":[{"delta":{"reasoning_content":null},"finish_reason":"stop"}],"usage":{"total_tokens":10}}"#
        ),
        SseEventCategory::UsageMeta
    );
    assert_eq!(
        classify_sse_event(
            None,
            r#"{"choices":[{"delta":{"reasoning_content":"Plan"}}]}"#
        ),
        SseEventCategory::Thinking
    );
    assert_eq!(
        classify_sse_event(None, r#"{"delta":{"reasoning": null,"content":"Hello"}}"#),
        SseEventCategory::Text
    );
}
