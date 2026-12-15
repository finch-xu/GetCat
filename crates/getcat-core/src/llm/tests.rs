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
    // 第一个块只有 role，不算首 token
    m.push_chunk(
        &sse(&[r#"{"choices":[{"delta":{"role":"assistant"}}]}"#]),
        50,
    );
    m.push_chunk(&sse(&[r#"{"choices":[{"delta":{"content":"Hel"}}]}"#]), 120);
    // 跨块切开的事件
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
    assert_eq!(metrics.ttft_ms, Some(120));
    assert_eq!(metrics.duration_ms, 1120);
    assert_eq!(metrics.input_tokens, Some(12));
    assert_eq!(metrics.output_tokens, Some(30));
    // 生成阶段 1000 ms 出 30 个 token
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
    assert_eq!(metrics.ttft_ms, None);
    assert_eq!(metrics.input_tokens, Some(7));
    assert_eq!(metrics.output_tokens, Some(4));
    assert_eq!(metrics.tokens_per_s(), Some(2.0));
}

#[test]
fn metrics_from_openai_and_responses_json() {
    let chat = br#"{"choices":[{"message":{"role":"assistant","content":"ok"}}],
        "usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
    let m = MetricsBuilder::new().finish(100, Some(chat));
    assert_eq!(m.text, "ok");
    assert_eq!((m.input_tokens, m.output_tokens), (Some(3), Some(1)));

    let responses = br#"{"output":[{"type":"message","content":[
        {"type":"output_text","text":"yes"}]}],
        "usage":{"input_tokens":5,"output_tokens":2}}"#;
    let m = MetricsBuilder::new().finish(100, Some(responses));
    assert_eq!(m.text, "yes");
    assert_eq!((m.input_tokens, m.output_tokens), (Some(5), Some(2)));

    // 认不出的 JSON / 非 JSON：没有文本、没有用量，但耗时照记
    let m = MetricsBuilder::new().finish(100, Some(b"<html>"));
    assert!(m.text.is_empty());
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
    // $3 / 百万输入 + $15 / 百万输出
    let c = cost(&m, 3.0, 15.0).unwrap();
    assert!((c - 0.033).abs() < 1e-9, "{c}");
    // 缺用量无法估算
    assert_eq!(cost(&Metrics::default(), 3.0, 15.0), None);
    // 只有输出用量时输入按 0 算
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
    // 首 token 后立刻结束：生成阶段为 0，退回按总耗时算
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
    // 展开后仍是合法 JSON，且内容就是原提示
    let body = r#"{"content":"{{prompt}}"}"#.replace("{{prompt}}", &v.value);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["content"], prompt);
    // GraphQL 的变量 / 查询里同样处在字符串字面量中
    let gql = BodyKind::GraphQl {
        query: String::new(),
        variables: String::new(),
        operation_name: String::new(),
    };
    assert_eq!(prompt_overlay(&gql, prompt).value, v.value);
    // 纯文本正文原样插入
    let text = BodyKind::Raw {
        format: RawFormat::Text,
        text: "{{prompt}}".into(),
    };
    assert_eq!(prompt_overlay(&text, prompt).value, prompt);
}
