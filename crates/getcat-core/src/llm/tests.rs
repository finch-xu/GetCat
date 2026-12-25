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
