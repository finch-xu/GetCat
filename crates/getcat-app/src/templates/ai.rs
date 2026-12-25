//! AI & LLM API templates (OpenAI, Anthropic, and Google Gemini).
//!
//! All authentication headers use `YOUR_API_KEY` placeholders so users replace them before sending.

use getcat_core::model::{BodyKind, KeyValue, Method, RawFormat, RequestBadge, RequestDraft};

use super::{RequestTemplate, TemplateCategory, TemplateTag};
use crate::state::request_tab::RequestSection;

fn json_post(url: &str, headers: &[(&str, &str)], body: &str) -> RequestDraft {
    RequestDraft {
        method: Method::Post,
        url: url.into(),
        headers: headers.iter().map(|(k, v)| KeyValue::new(*k, *v)).collect(),
        body: BodyKind::Raw {
            format: RawFormat::Json,
            text: body.into(),
        },
        ..Default::default()
    }
}

const OPENAI_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Authorization", "Bearer YOUR_API_KEY"),
];

const OPENAI_STREAM_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "text/event-stream"),
    ("Authorization", "Bearer YOUR_API_KEY"),
];

const ANTHROPIC_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("x-api-key", "YOUR_API_KEY"),
    ("anthropic-version", "2023-06-01"),
];

const ANTHROPIC_STREAM_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "text/event-stream"),
    ("x-api-key", "YOUR_API_KEY"),
    ("anthropic-version", "2023-06-01"),
];

const GEMINI_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("x-goog-api-key", "YOUR_API_KEY"),
];

const GEMINI_STREAM_HEADERS: &[(&str, &str)] = &[
    ("Content-Type", "application/json"),
    ("Accept", "text/event-stream"),
    ("x-goog-api-key", "YOUR_API_KEY"),
];

const OPENAI_CHAT_TEXT: &str = r#"{
  "model": "gpt-5.6",
  "messages": [
    { "role": "user", "content": "Explain HTTP status code 429 in one sentence." }
  ]
}"#;

const OPENAI_CHAT_VISION: &str = r#"{
  "model": "gpt-5.6",
  "messages": [
    {
      "role": "user",
      "content": [
        { "type": "text", "text": "What is in this image?" },
        {
          "type": "image_url",
          "image_url": {
            "url": "https://upload.wikimedia.org/wikipedia/commons/a/a7/Camponotus_flavomarginatus_ant.jpg",
            "detail": "auto"
          }
        }
      ]
    }
  ],
  "max_completion_tokens": 1024
}"#;

const OPENAI_CHAT_STREAM: &str = r#"{
  "model": "gpt-5.6",
  "stream": true,
  "stream_options": { "include_usage": true },
  "messages": [
    { "role": "user", "content": "Explain HTTP status code 429 in one sentence." }
  ]
}"#;

const OPENAI_RESPONSES_TEXT: &str = r#"{
  "model": "gpt-5.6",
  "input": "Explain HTTP status code 429 in one sentence."
}"#;

const OPENAI_RESPONSES_VISION: &str = r#"{
  "model": "gpt-5.6",
  "input": [
    {
      "role": "user",
      "content": [
        { "type": "input_text", "text": "What is in this image?" },
        {
          "type": "input_image",
          "image_url": "https://upload.wikimedia.org/wikipedia/commons/a/a7/Camponotus_flavomarginatus_ant.jpg"
        }
      ]
    }
  ],
  "max_output_tokens": 1024
}"#;

const OPENAI_RESPONSES_STREAM: &str = r#"{
  "model": "gpt-5.6",
  "stream": true,
  "input": "Explain HTTP status code 429 in one sentence."
}"#;

const ANTHROPIC_MESSAGES_TEXT: &str = r#"{
  "model": "claude-opus-5",
  "max_tokens": 1024,
  "messages": [
    { "role": "user", "content": "Explain HTTP status code 429 in one sentence." }
  ]
}"#;

const ANTHROPIC_MESSAGES_VISION: &str = r#"{
  "model": "claude-opus-5",
  "max_tokens": 1024,
  "messages": [
    {
      "role": "user",
      "content": [
        {
          "type": "image",
          "source": {
            "type": "url",
            "url": "https://upload.wikimedia.org/wikipedia/commons/a/a7/Camponotus_flavomarginatus_ant.jpg"
          }
        },
        { "type": "text", "text": "What is in this image?" }
      ]
    }
  ]
}"#;

const ANTHROPIC_MESSAGES_STREAM: &str = r#"{
  "model": "claude-opus-5",
  "max_tokens": 1024,
  "stream": true,
  "messages": [
    { "role": "user", "content": "Explain HTTP status code 429 in one sentence." }
  ]
}"#;

const GEMINI_GENERATE_BODY: &str = r#"{
  "contents": [
    {
      "role": "user",
      "parts": [
        { "text": "Explain HTTP status code 429 in one sentence." }
      ]
    }
  ]
}"#;

const GEMINI_INTERACTIONS_TEXT: &str = r#"{
  "model": "gemini-4-hydrogen",
  "input": "Explain HTTP status code 429 in one sentence."
}"#;

const GEMINI_INTERACTIONS_VISION: &str = r#"{
  "model": "gemini-4-hydrogen",
  "input": [
    { "type": "text", "text": "What is in this image?" },
    {
      "type": "image",
      "uri": "https://upload.wikimedia.org/wikipedia/commons/a/a7/Camponotus_flavomarginatus_ant.jpg",
      "mime_type": "image/jpeg"
    }
  ]
}"#;

const GEMINI_INTERACTIONS_STREAM: &str = r#"{
  "model": "gemini-4-hydrogen",
  "stream": true,
  "input": "Explain HTTP status code 429 in one sentence."
}"#;

fn build_openai_chat_text() -> RequestDraft {
    json_post(
        "https://api.openai.com/v1/chat/completions",
        OPENAI_HEADERS,
        OPENAI_CHAT_TEXT,
    )
}

fn build_openai_chat_vision() -> RequestDraft {
    json_post(
        "https://api.openai.com/v1/chat/completions",
        OPENAI_HEADERS,
        OPENAI_CHAT_VISION,
    )
}

fn build_openai_chat_stream() -> RequestDraft {
    json_post(
        "https://api.openai.com/v1/chat/completions",
        OPENAI_STREAM_HEADERS,
        OPENAI_CHAT_STREAM,
    )
}

fn build_openai_responses_text() -> RequestDraft {
    json_post(
        "https://api.openai.com/v1/responses",
        OPENAI_HEADERS,
        OPENAI_RESPONSES_TEXT,
    )
}

fn build_openai_responses_vision() -> RequestDraft {
    json_post(
        "https://api.openai.com/v1/responses",
        OPENAI_HEADERS,
        OPENAI_RESPONSES_VISION,
    )
}

fn build_openai_responses_stream() -> RequestDraft {
    json_post(
        "https://api.openai.com/v1/responses",
        OPENAI_STREAM_HEADERS,
        OPENAI_RESPONSES_STREAM,
    )
}

fn build_anthropic_messages_text() -> RequestDraft {
    json_post(
        "https://api.anthropic.com/v1/messages",
        ANTHROPIC_HEADERS,
        ANTHROPIC_MESSAGES_TEXT,
    )
}

fn build_anthropic_messages_vision() -> RequestDraft {
    json_post(
        "https://api.anthropic.com/v1/messages",
        ANTHROPIC_HEADERS,
        ANTHROPIC_MESSAGES_VISION,
    )
}

fn build_anthropic_messages_stream() -> RequestDraft {
    json_post(
        "https://api.anthropic.com/v1/messages",
        ANTHROPIC_STREAM_HEADERS,
        ANTHROPIC_MESSAGES_STREAM,
    )
}

fn build_gemini_generate_text() -> RequestDraft {
    json_post(
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent",
        GEMINI_HEADERS,
        GEMINI_GENERATE_BODY,
    )
}

fn build_gemini_generate_stream() -> RequestDraft {
    json_post(
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse",
        GEMINI_STREAM_HEADERS,
        GEMINI_GENERATE_BODY,
    )
}

fn build_gemini_interactions_text() -> RequestDraft {
    json_post(
        "https://generativelanguage.googleapis.com/v1beta/interactions",
        GEMINI_HEADERS,
        GEMINI_INTERACTIONS_TEXT,
    )
}

fn build_gemini_interactions_vision() -> RequestDraft {
    json_post(
        "https://generativelanguage.googleapis.com/v1beta/interactions",
        GEMINI_HEADERS,
        GEMINI_INTERACTIONS_VISION,
    )
}

fn build_gemini_interactions_stream() -> RequestDraft {
    json_post(
        "https://generativelanguage.googleapis.com/v1beta/interactions",
        GEMINI_STREAM_HEADERS,
        GEMINI_INTERACTIONS_STREAM,
    )
}

pub(super) static TEMPLATES: &[RequestTemplate] = &[
    RequestTemplate {
        id: "openai-chat-text",
        category: TemplateCategory::Ai,
        title_override: Some("OpenAI · Chat Completions"),
        title_key: "",
        desc_key: "sidebar.templates.items.openai_chat_text.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Text, TemplateTag::ApiKey],
        keywords: &["openai", "gpt", "chat", "completions", "llm", "ai", "text"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_openai_chat_text,
    },
    RequestTemplate {
        id: "openai-chat-vision",
        category: TemplateCategory::Ai,
        title_override: Some("OpenAI · Chat Vision"),
        title_key: "",
        desc_key: "sidebar.templates.items.openai_chat_vision.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Vision, TemplateTag::ApiKey],
        keywords: &[
            "openai",
            "gpt",
            "chat",
            "vision",
            "image",
            "multimodal",
            "llm",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_openai_chat_vision,
    },
    RequestTemplate {
        id: "openai-chat-stream",
        category: TemplateCategory::Ai,
        title_override: Some("OpenAI · Chat Stream"),
        title_key: "",
        desc_key: "sidebar.templates.items.openai_chat_stream.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: Some("SSE"),
        tags: &[TemplateTag::Stream, TemplateTag::ApiKey],
        keywords: &[
            "openai", "gpt", "chat", "stream", "sse", "usage", "ttft", "tokens",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_openai_chat_stream,
    },
    RequestTemplate {
        id: "openai-responses-text",
        category: TemplateCategory::Ai,
        title_override: Some("OpenAI · Responses"),
        title_key: "",
        desc_key: "sidebar.templates.items.openai_responses_text.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Text, TemplateTag::ApiKey],
        keywords: &["openai", "responses", "gpt", "llm", "text"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_openai_responses_text,
    },
    RequestTemplate {
        id: "openai-responses-vision",
        category: TemplateCategory::Ai,
        title_override: Some("OpenAI · Responses Vision"),
        title_key: "",
        desc_key: "sidebar.templates.items.openai_responses_vision.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Vision, TemplateTag::ApiKey],
        keywords: &[
            "openai",
            "responses",
            "vision",
            "input_image",
            "image",
            "multimodal",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_openai_responses_vision,
    },
    RequestTemplate {
        id: "openai-responses-stream",
        category: TemplateCategory::Ai,
        title_override: Some("OpenAI · Responses Stream"),
        title_key: "",
        desc_key: "sidebar.templates.items.openai_responses_stream.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: Some("SSE"),
        tags: &[TemplateTag::Stream, TemplateTag::ApiKey],
        keywords: &["openai", "responses", "stream", "sse", "ttft", "tokens"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_openai_responses_stream,
    },
    RequestTemplate {
        id: "anthropic-messages-text",
        category: TemplateCategory::Ai,
        title_override: Some("Anthropic · Messages"),
        title_key: "",
        desc_key: "sidebar.templates.items.anthropic_messages_text.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Text, TemplateTag::ApiKey],
        keywords: &["anthropic", "claude", "messages", "llm", "text"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_anthropic_messages_text,
    },
    RequestTemplate {
        id: "anthropic-messages-vision",
        category: TemplateCategory::Ai,
        title_override: Some("Anthropic · Messages Vision"),
        title_key: "",
        desc_key: "sidebar.templates.items.anthropic_messages_vision.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Vision, TemplateTag::ApiKey],
        keywords: &[
            "anthropic",
            "claude",
            "messages",
            "vision",
            "image",
            "multimodal",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_anthropic_messages_vision,
    },
    RequestTemplate {
        id: "anthropic-messages-stream",
        category: TemplateCategory::Ai,
        title_override: Some("Anthropic · Messages Stream"),
        title_key: "",
        desc_key: "sidebar.templates.items.anthropic_messages_stream.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: Some("SSE"),
        tags: &[TemplateTag::Stream, TemplateTag::ApiKey],
        keywords: &[
            "anthropic",
            "claude",
            "messages",
            "stream",
            "sse",
            "ttft",
            "tokens",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_anthropic_messages_stream,
    },
    RequestTemplate {
        id: "gemini-generate-text",
        category: TemplateCategory::Ai,
        title_override: Some("Gemini · generateContent"),
        title_key: "",
        desc_key: "sidebar.templates.items.gemini_generate_text.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Text, TemplateTag::ApiKey],
        keywords: &["google", "gemini", "generateContent", "llm", "ai", "text"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_gemini_generate_text,
    },
    RequestTemplate {
        id: "gemini-generate-stream",
        category: TemplateCategory::Ai,
        title_override: Some("Gemini · streamGenerateContent"),
        title_key: "",
        desc_key: "sidebar.templates.items.gemini_generate_stream.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: Some("SSE"),
        tags: &[TemplateTag::Stream, TemplateTag::ApiKey],
        keywords: &["google", "gemini", "stream", "sse", "llm", "ai"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_gemini_generate_stream,
    },
    RequestTemplate {
        id: "gemini-interactions-text",
        category: TemplateCategory::Ai,
        title_override: Some("Gemini · Interactions"),
        title_key: "",
        desc_key: "sidebar.templates.items.gemini_interactions_text.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Text, TemplateTag::ApiKey],
        keywords: &["google", "gemini", "interactions", "llm", "ai", "text"],
        initial_section: Some(RequestSection::Body),
        build_draft: build_gemini_interactions_text,
    },
    RequestTemplate {
        id: "gemini-interactions-vision",
        category: TemplateCategory::Ai,
        title_override: Some("Gemini · Interactions Vision"),
        title_key: "",
        desc_key: "sidebar.templates.items.gemini_interactions_vision.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: None,
        tags: &[TemplateTag::Vision, TemplateTag::ApiKey],
        keywords: &[
            "google",
            "gemini",
            "interactions",
            "vision",
            "image",
            "multimodal",
            "llm",
            "ai",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_gemini_interactions_vision,
    },
    RequestTemplate {
        id: "gemini-interactions-stream",
        category: TemplateCategory::Ai,
        title_override: Some("Gemini · Interactions Stream"),
        title_key: "",
        desc_key: "sidebar.templates.items.gemini_interactions_stream.desc",
        badge: RequestBadge::Method(Method::Post),
        badge_label_override: Some("SSE"),
        tags: &[TemplateTag::Stream, TemplateTag::ApiKey],
        keywords: &[
            "google",
            "gemini",
            "interactions",
            "stream",
            "sse",
            "ttft",
            "tokens",
            "llm",
            "ai",
        ],
        initial_section: Some(RequestSection::Body),
        build_draft: build_gemini_interactions_stream,
    },
];
