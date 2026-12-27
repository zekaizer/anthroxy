//! A `kind = "openai"` backend: Messages in, Chat Completions out, and back.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{Value, json};

use support::mock_upstream::{echo, json_response};
use support::openai::{
    chunk, completion, config_with_openai_backend, events, frame, sse_response, usage_and_done,
};
use support::router::{
    TOKEN, assert_images_refused, assert_thread_refused, config_with_backend, messages_body,
    tools_body,
};
use support::{MockUpstream, TestRouter};

fn claude_code_request(stream: bool) -> Value {
    json!({
        "model": "qwen",
        "max_tokens": 4096,
        "stream": stream,
        "temperature": 1.0,
        "top_k": 40,
        "stop_sequences": ["END"],
        "system": [
            {"type": "text", "text": "You are Claude Code.", "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": "Be brief."}
        ],
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "read a.rs"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}
            ]},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "plan", "signature": "sig"},
                {"type": "text", "text": "Reading"},
                {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"path": "a.rs"}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "fn main() {}"}]}
            ]},
            {"role": "system", "content": [{"type": "text", "text": "# Environment\ncwd changed", "cache_control": {"type": "ephemeral"}}]}
        ],
        "output_config": {"effort": "high"},
        "tools": [{"name": "Read", "description": "Read a file", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}}],
        "tool_choice": {"type": "auto"},
        "metadata": {"user_id": "u1"},
        "thinking": {"type": "enabled", "budget_tokens": 1024},
        "context_management": {"edits": []}
    })
}

#[tokio::test]
async fn translates_messages_request_to_chat_completions() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;

    let res = router
        .post("/v1/messages?beta=true", &claude_code_request(false))
        .header("anthropic-beta", "context-management-2025-06-27")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());

    let received = upstream.last();
    assert_eq!(received.path_and_query, "/v1/chat/completions");
    assert_eq!(
        received.header("authorization"),
        Some("Bearer backend-secret-key")
    );
    assert_eq!(received.header("anthropic-version"), None);
    assert_eq!(received.header("anthropic-beta"), None);
    assert_eq!(
        received.json(),
        json!({
            "model": "qwen-32b",
            "messages": [
                {"role": "system", "content": "You are Claude Code.\n\nBe brief."},
                {"role": "user", "content": [
                    {"type": "text", "text": "read a.rs"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
                ]},
                {"role": "assistant", "content": "Reading", "tool_calls": [
                    {"id": "toolu_1", "type": "function", "function": {"name": "Read", "arguments": "{\"path\":\"a.rs\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "toolu_1", "content": "fn main() {}"},
                {"role": "system", "content": "# Environment\ncwd changed"}
            ],
            "tools": [{"type": "function", "function": {"name": "Read", "description": "Read a file", "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}}],
            "tool_choice": "auto",
            "max_tokens": 4096,
            "temperature": 1.0,
            "stop": ["END"],
            "reasoning_effort": "high",
            "user": "u1",
            "stream": false
        })
    );
}

#[tokio::test]
async fn mid_conversation_system_merge_leaves_one_leading_system_message() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let config = config_with_openai_backend(&upstream.url(), "").replace(
        "kind = \"openai\"",
        "kind = \"openai\"\nmid_conversation_system = \"merge\"",
    );
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    let messages = upstream.last().json()["messages"].clone();
    let roles: Vec<&str> = messages
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["role"].as_str().unwrap())
        .collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool"]);
    assert_eq!(
        messages[0]["content"],
        "You are Claude Code.\n\nBe brief.\n\n# Environment\ncwd changed"
    );
}

#[tokio::test]
async fn a_model_mid_conversation_system_overrides_the_backend() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let config = config_with_openai_backend(&upstream.url(), "").replace(
        "upstream_model = \"qwen-32b\"",
        "upstream_model = \"qwen-32b\"\nmid_conversation_system = \"user\"",
    );
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    assert_eq!(
        upstream.last().json()["messages"][4],
        json!({"role": "user", "content": "<system-reminder>\n# Environment\ncwd changed\n</system-reminder>"})
    );

    let mut body = claude_code_request(false);
    body["model"] = json!("other");
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    assert_eq!(upstream.last().json()["messages"][4]["role"], "system");
}

#[tokio::test]
async fn set_fields_are_set_in_the_chat_completions_body() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let config = config_with_openai_backend(&upstream.url(), "").replace(
        "kind = \"openai\"",
        r#"kind = "openai"
set_fields = { "extraData.clientVersion" = "1.2.3", "extraData.sessionId" = "{header:x-claude-code-session-id}", "chat_template_kwargs.enable_thinking" = false, user = "gateway-user" }"#,
    );
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .header("x-claude-code-session-id", "e96634a3-fa28")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    let sent = upstream.last();
    assert_eq!(sent.path_and_query, "/v1/chat/completions");
    let sent = sent.json();
    assert_eq!(
        sent["extraData"],
        json!({"clientVersion": "1.2.3", "sessionId": "e96634a3-fa28"})
    );
    assert_eq!(
        sent["chat_template_kwargs"],
        json!({"enable_thinking": false})
    );
    assert_eq!(
        sent["user"], "gateway-user",
        "over what the translation wrote from metadata.user_id"
    );
    assert_eq!(sent["model"], "qwen-32b");
    assert_eq!(sent["messages"][0]["role"], "system");
}

#[tokio::test]
async fn drop_fields_apply_before_translation() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let config = config_with_openai_backend(&upstream.url(), "").replace(
        "kind = \"openai\"",
        "kind = \"openai\"\ndrop_fields = [\"temperature\"]",
    );
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(upstream.last().json().get("temperature").is_none());
}

#[tokio::test]
async fn streams_reasoning_text_and_tool_calls_as_anthropic_events() {
    let upstream = MockUpstream::start(|_| {
        let mut frames = vec![
            chunk(json!({"role": "assistant", "content": ""}), None),
            chunk(json!({"reasoning_content": "plan "}), None),
            chunk(json!({"reasoning_content": "it"}), None),
            chunk(json!({"content": "Read"}), None),
            chunk(json!({"content": "ing"}), None),
            chunk(json!({"tool_calls": [{"index": 0, "id": "call_a", "type": "function", "function": {"name": "Read", "arguments": ""}}]}), None),
            chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"path\":"}}]}), None),
            chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"a.rs\"}"}}]}), None),
            chunk(json!({}), Some("tool_calls")),
        ];
        frames.extend(usage_and_done(12, 34));
        sse_response(frames, Duration::from_millis(1))
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;

    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    let text = res.text().await.unwrap();
    assert_eq!(
        events(&text),
        vec![
            (
                "message_start".to_owned(),
                json!({"type": "message_start", "message": {"id": "chatcmpl-1", "type": "message", "role": "assistant", "model": "qwen-32b", "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 0, "output_tokens": 0}}})
            ),
            (
                "content_block_start".to_owned(),
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}})
            ),
            (
                "content_block_delta".to_owned(),
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "plan "}})
            ),
            (
                "content_block_delta".to_owned(),
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "it"}})
            ),
            (
                "content_block_stop".to_owned(),
                json!({"type": "content_block_stop", "index": 0})
            ),
            (
                "content_block_start".to_owned(),
                json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}})
            ),
            (
                "content_block_delta".to_owned(),
                json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Read"}})
            ),
            (
                "content_block_delta".to_owned(),
                json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "ing"}})
            ),
            (
                "content_block_stop".to_owned(),
                json!({"type": "content_block_stop", "index": 1})
            ),
            (
                "content_block_start".to_owned(),
                json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "call_a", "name": "Read", "input": {}}})
            ),
            (
                "content_block_delta".to_owned(),
                json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"path\":"}})
            ),
            (
                "content_block_delta".to_owned(),
                json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "\"a.rs\"}"}})
            ),
            (
                "content_block_stop".to_owned(),
                json!({"type": "content_block_stop", "index": 2})
            ),
            (
                "message_delta".to_owned(),
                json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"input_tokens": 12, "output_tokens": 34}})
            ),
            ("message_stop".to_owned(), json!({"type": "message_stop"})),
        ]
    );
    let sent = upstream.last().json();
    assert_eq!(sent["stream"], json!(true));
    assert_eq!(sent["stream_options"], json!({"include_usage": true}));
}

#[tokio::test]
async fn parallel_tool_calls_become_separate_blocks() {
    let upstream = MockUpstream::start(|_| {
        let mut frames = vec![
            chunk(json!({"role": "assistant"}), None),
            chunk(json!({"tool_calls": [
                {"index": 0, "id": "call_a", "function": {"name": "Read", "arguments": "{\"pa"}},
                {"index": 1, "id": "call_b", "function": {"name": "Bash", "arguments": "{\"cmd\":"}}
            ]}), None),
            chunk(json!({"tool_calls": [{"index": 1, "function": {"arguments": "\"ls\"}"}}]}), None),
            chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "th\":\"a\"}"}}]}), None),
            chunk(json!({}), Some("tool_calls")),
        ];
        frames.extend(usage_and_done(1, 2));
        sse_response(frames, Duration::from_millis(1))
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let text = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let mut arguments = std::collections::BTreeMap::new();
    let mut names = std::collections::BTreeMap::new();
    for (event, data) in events(&text) {
        match event.as_str() {
            "content_block_start" => {
                names.insert(
                    data["index"].as_u64().unwrap(),
                    data["content_block"]["id"].as_str().unwrap().to_owned(),
                );
            }
            "content_block_delta" if data["delta"]["type"] == "input_json_delta" => {
                arguments
                    .entry(data["index"].as_u64().unwrap())
                    .or_insert_with(String::new)
                    .push_str(data["delta"]["partial_json"].as_str().unwrap());
            }
            _ => {}
        }
    }
    assert_eq!(names[&0], "call_a");
    assert_eq!(names[&1], "call_b");
    assert_eq!(arguments[&0], "{\"path\":\"a\"}");
    assert_eq!(arguments[&1], "{\"cmd\":\"ls\"}");
}

#[tokio::test]
async fn finish_reasons_map_to_stop_reasons() {
    for (finish, expected) in [
        ("stop", "end_turn"),
        ("length", "max_tokens"),
        ("tool_calls", "tool_use"),
        ("content_filter", "refusal"),
    ] {
        let upstream = MockUpstream::start(move |_| {
            let mut frames = vec![chunk(
                json!({"role": "assistant", "content": "x"}),
                Some(finish),
            )];
            frames.extend(usage_and_done(1, 1));
            sse_response(frames, Duration::ZERO)
        })
        .await;
        let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
        let text = router
            .post("/v1/messages", &claude_code_request(true))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let (_, delta) = events(&text)
            .into_iter()
            .find(|(e, _)| e == "message_delta")
            .unwrap_or_else(|| panic!("{finish}: {text}"));
        assert_eq!(delta["delta"]["stop_reason"], expected, "{finish}");
    }
}

#[tokio::test]
async fn mid_stream_drop_yields_error_event() {
    let upstream = MockUpstream::start(|_| {
        let chunks = futures_util::stream::iter(0..3).then(|i| async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            match i {
                0 => Ok(chunk(
                    json!({"role": "assistant", "content": "partial"}),
                    None,
                )),
                1 => Ok(chunk(json!({"content": " text"}), None)),
                _ => Err(std::io::Error::other("connection reset")),
            }
        });
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(chunks))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let mut stream = res.bytes_stream();
    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) => text.push_str(std::str::from_utf8(&bytes).unwrap()),
            Err(_) => break,
        }
    }
    let all = events(&text);
    let (last, data) = all.last().unwrap();
    assert_eq!(last, "error", "{text}");
    assert_eq!(data["error"]["type"], "api_error");
    let message = data["error"]["message"].as_str().unwrap();
    assert_eq!(
        message,
        "[backend mock] connection lost mid-stream: error decoding response body"
    );
    assert!(all.iter().filter(|(e, _)| e == "error").count() == 1);
    assert!(
        all.iter()
            .any(|(e, d)| e == "content_block_delta" && d["delta"]["text"] == "partial")
    );
}

#[tokio::test]
async fn error_chunk_mid_stream_yields_error_event() {
    let upstream = MockUpstream::start(|_| {
        sse_response(
            vec![
                chunk(json!({"role": "assistant", "content": "hi"}), None),
                frame(&json!({"error": {"message": "overloaded", "type": "server_error"}})),
                chunk(json!({"content": "ignored"}), Some("stop")),
                "data: [DONE]\n\n".to_owned(),
            ],
            Duration::ZERO,
        )
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let text = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let all = events(&text);
    let (last, data) = all.last().unwrap();
    assert_eq!(last, "error", "{text}");
    assert_eq!(data["error"]["message"], "overloaded");
    assert!(
        !text.contains("ignored") && !text.contains("message_stop"),
        "{text}"
    );
}

#[tokio::test]
async fn upstream_content_type_variants_are_normalized() {
    let upstream = MockUpstream::start(|_| {
        let mut frames = vec![chunk(
            json!({"role": "assistant", "content": "x"}),
            Some("stop"),
        )];
        frames.extend(usage_and_done(1, 1));
        let mut response = sse_response(frames, Duration::ZERO);
        response.headers_mut().insert(
            "content-type",
            "text/event-stream; charset=utf-8".parse().unwrap(),
        );
        response
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    assert_eq!(res.headers()["cache-control"], "no-cache");
    assert_eq!(res.headers().get_all("content-type").iter().count(), 1);
}

#[tokio::test]
async fn upstream_is_drained_after_an_error_event() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = MockUpstream::start(|_| {
        sse_response(
            vec![
                chunk(json!({"role": "assistant", "content": "hi"}), None),
                frame(&json!({"error": {"message": "overloaded"}})),
                chunk(json!({"content": "after-the-error"}), Some("stop")),
                "data: [DONE]\n\n".to_owned(),
            ],
            Duration::from_millis(10),
        )
    })
    .await;
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), &extra)).await;
    let text = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!text.contains("after-the-error"), "{text}");

    let mut entry = None;
    for _ in 0..100 {
        let found = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                std::fs::read(p.join("meta.json"))
                    .map(|m| String::from_utf8_lossy(&m).contains("outcome"))
                    .unwrap_or(false)
            });
        if found.is_some() {
            entry = found;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let entry = entry.expect("a finished body log entry");
    let meta: Value =
        serde_json::from_slice(&std::fs::read(entry.join("meta.json")).unwrap()).unwrap();
    assert_eq!(
        meta["outcome"], "upstream_error: api_error: overloaded",
        "what the client was told"
    );
    let recorded = std::fs::read_to_string(entry.join("response.sse")).unwrap();
    assert!(
        recorded.contains("after-the-error"),
        "the backend's bytes are recorded in full"
    );
}

#[tokio::test]
async fn openai_error_becomes_anthropic_error() {
    let upstream = MockUpstream::start(|received| {
        if received.header("authorization") == Some("Bearer backend-secret-key") {
            json_response(401, json!({"error": {"message": "bad key", "type": "invalid_request_error", "param": null, "code": "invalid_api_key"}}))
        } else {
            json_response(500, json!({}))
        }
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    assert_eq!(res.headers()["content-type"], "application/json");
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    let request_id = res.headers()["x-request-id"].to_str().unwrap().to_owned();
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "authentication_error");
    assert_eq!(body["error"]["message"], "bad key");
    assert_eq!(body["request_id"], request_id);

    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(503)
            .header("content-type", "text/html")
            .body(Body::from("<html>gateway down</html>"))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 503);
    assert_eq!(
        res.headers()["content-type"],
        "application/json",
        "the router's document replaces the backend's content-type"
    );
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "api_error");
    assert_eq!(body["error"]["message"], "<html>gateway down</html>");
}

#[tokio::test]
async fn a_rate_limit_keeps_the_backends_retry_headers() {
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(429)
            .header("content-type", "application/json")
            .header("retry-after", "7")
            .header("x-should-retry", "true")
            .body(Body::from(
                r#"{"error":{"message":"Rate limit reached","type":"requests","code":"rate_limit_exceeded"}}"#,
            ))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 429);
    assert_eq!(res.headers()["retry-after"], "7");
    assert_eq!(res.headers()["x-should-retry"], "true");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert_eq!(body["error"]["message"], "Rate limit reached");
}

/// LM Studio's answer to a prompt over its context, as an HTTP 400 body.
const LM_STUDIO_OVERFLOW: &str = r#"{"error":"Engine protocol predict request returned 400: {\"error\":{\"code\":400,\"message\":\"request (60016 tokens) exceeds the available context size (8192 tokens), try increasing it\",\"type\":\"exceed_context_size_error\",\"n_prompt_tokens\":60016,\"n_ctx\":8192}}"}"#;

/// The same answer inside an event stream that began with HTTP 200.
const LM_STUDIO_STREAMED_OVERFLOW: &str = r#"{"error":{"message":"Engine protocol predict request returned 400: {\"error\":{\"code\":400,\"message\":\"request (60016 tokens) exceeds the available context size (8192 tokens), try increasing it\",\"type\":\"exceed_context_size_error\",\"n_prompt_tokens\":60016,\"n_ctx\":8192}}"},"message":"Engine protocol predict request returned 400: {\"error\":{\"code\":400,\"message\":\"request (60016 tokens) exceeds the available context size (8192 tokens), try increasing it\",\"type\":\"exceed_context_size_error\",\"n_prompt_tokens\":60016,\"n_ctx\":8192}}"}"#;

/// What Claude Code compacts the conversation on for LM Studio's refusal: the
/// sizes its words give, then the words.
fn compaction_message() -> String {
    let detail = serde_json::from_str::<Value>(LM_STUDIO_OVERFLOW).unwrap()["error"]
        .as_str()
        .unwrap()
        .to_owned();
    format!("prompt is too long: 60016 tokens > 8192 maximum ({detail})")
}

/// A backend answering every request with `status` and the JSON `body`.
async fn refusing(status: u16, body: &'static str) -> MockUpstream {
    MockUpstream::start(move |_| {
        Response::builder()
            .status(status)
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap()
    })
    .await
}

#[tokio::test]
async fn a_context_overflow_reaches_the_client_with_its_sizes() {
    let upstream = refusing(400, LM_STUDIO_OVERFLOW).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(body["error"]["message"], compaction_message());
}

#[tokio::test]
async fn an_overflow_of_prompt_plus_output_is_worded_as_a_max_tokens_overflow() {
    const VLLM: &str = r#"{"object":"error","message":"This model's maximum context length is 8192 tokens. However, you requested 9000 tokens (7000 in the messages, 2000 in the completion). Please reduce the length of the messages or completion.","type":"BadRequestError","param":null,"code":400}"#;
    let upstream = refusing(400, VLLM).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(
        body["error"]["message"],
        "input length and `max_tokens` exceed context limit: 7000 + 2000 > 8192 (This model's maximum context length is 8192 tokens. However, you requested 9000 tokens (7000 in the messages, 2000 in the completion). Please reduce the length of the messages or completion.)"
    );
}

#[tokio::test]
async fn an_overflow_without_sizes_keeps_the_backends_words_after_the_prefix() {
    let upstream = refusing(400, r#"{"error":"The context size has been exceeded."}"#).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(
        body["error"]["message"],
        "prompt is too long: The context size has been exceeded."
    );
}

#[tokio::test]
async fn an_openai_backends_overflow_is_a_400_whatever_status_it_came_with() {
    for status in [400, 500, 503] {
        let upstream = refusing(status, LM_STUDIO_OVERFLOW).await;
        let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
        let res = router
            .post("/v1/messages", &claude_code_request(false))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400, "{status}");
        assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
        assert_eq!(res.headers()["content-type"], "application/json");
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert_eq!(body["error"]["message"], compaction_message());
    }
}

#[tokio::test]
async fn an_openai_backends_overflow_tells_the_client_not_to_retry() {
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(500)
            .header("content-type", "application/json")
            .header("x-should-retry", "true")
            .header("x-trace", "t-1")
            .body(Body::from(LM_STUDIO_OVERFLOW))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(res.headers().get_all("x-should-retry").iter().count(), 1);
    assert_eq!(res.headers()["x-should-retry"], "false");
    assert_eq!(res.headers()["x-trace"], "t-1");
}

#[tokio::test]
async fn a_context_overflow_document_answered_200_is_a_400() {
    let upstream = refusing(200, LM_STUDIO_OVERFLOW).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    assert_eq!(res.headers()["x-should-retry"], "false");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(body["error"]["message"], compaction_message());

    let upstream = refusing(200, r#"{"error":{"message":"boom"}}"#).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502, "any other error document stays a 502");
    assert!(res.headers().get("x-should-retry").is_none());
}

#[tokio::test]
async fn a_context_overflow_document_answered_200_to_a_streaming_request_is_a_400() {
    let upstream = refusing(200, LM_STUDIO_OVERFLOW).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(res.headers()["x-should-retry"], "false");
    assert_eq!(res.headers()["content-type"], "application/json");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(body["error"]["message"], compaction_message());

    let upstream = refusing(200, r#"{"error":{"message":"boom"}}"#).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "any other error document is replayed");
    let text = res.text().await.unwrap();
    let all = events(&text);
    assert_eq!(all.len(), 1, "{text}");
    assert_eq!(all[0].0, "error");
    assert_eq!(all[0].1["error"]["message"], "boom");
}

#[tokio::test]
async fn a_streamed_context_overflow_is_a_sized_error_event_on_a_200() {
    let upstream = MockUpstream::start(|_| {
        sse_response(
            vec![format!(
                "event: error\ndata: {LM_STUDIO_STREAMED_OVERFLOW}\n\n"
            )],
            Duration::ZERO,
        )
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let text = res.text().await.unwrap();
    let all = events(&text);
    assert_eq!(all.len(), 1, "{text}");
    let (event, data) = &all[0];
    assert_eq!(event, "error");
    assert_eq!(data["error"]["type"], "invalid_request_error");
    assert_eq!(
        data["error"]["message"],
        compaction_message(),
        "the event carries what the document form does"
    );
}

#[tokio::test]
async fn non_stream_response_becomes_message_document() {
    let upstream = MockUpstream::start(|_| {
        completion(
            json!({
                "role": "assistant",
                "reasoning_content": "plan",
                "content": "Reading",
                "tool_calls": [{"id": "call_a", "type": "function", "function": {"name": "Read", "arguments": "{\"path\":\"a\"}"}}]
            }),
            "tool_calls",
        )
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "application/json");
    let body: Value = res.json().await.unwrap();
    assert_eq!(
        body,
        json!({
            "id": "chatcmpl-9",
            "type": "message",
            "role": "assistant",
            "model": "qwen-32b",
            "content": [
                {"type": "thinking", "thinking": "plan"},
                {"type": "text", "text": "Reading"},
                {"type": "tool_use", "id": "call_a", "name": "Read", "input": {"path": "a"}}
            ],
            "stop_reason": "tool_use",
            "stop_sequence": null,
            "usage": {"input_tokens": 5, "output_tokens": 7}
        })
    );

    let upstream = MockUpstream::start(|_| json_response(200, json!({"unexpected": true}))).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "api_error");
    assert!(
        body["error"]["message"].as_str().unwrap().contains("mock"),
        "{body}"
    );
}

#[tokio::test]
async fn events_are_not_buffered() {
    let upstream = MockUpstream::start(|_| {
        let mut frames = vec![
            chunk(json!({"role": "assistant", "content": "a"}), None),
            chunk(json!({"content": "b"}), None),
            chunk(json!({"content": "c"}), Some("stop")),
        ];
        frames.extend(usage_and_done(1, 3));
        sse_response(frames, Duration::from_millis(150))
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let started = Instant::now();
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    let mut stream = res.bytes_stream();
    let mut arrivals = Vec::new();
    while let Some(chunk) = stream.next().await {
        chunk.unwrap();
        arrivals.push(started.elapsed());
    }
    assert!(arrivals.len() >= 3, "{arrivals:?}");
    let spread = *arrivals.last().unwrap() - arrivals[0];
    assert!(
        spread >= Duration::from_millis(250),
        "chunks were buffered: {arrivals:?}"
    );
}

#[tokio::test]
async fn count_tokens_on_openai_backend_is_404() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let upstream = MockUpstream::start(move |received| {
        seen.fetch_add(1, Ordering::SeqCst);
        echo(received)
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages/count_tokens", &messages_body("qwen"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "not_found_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("count_tokens"),
        "{body}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "the backend is never asked"
    );
}

#[tokio::test]
async fn untranslatable_requests_are_400_naming_the_block() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let mut body = messages_body("qwen");
    body["messages"] = json!([{"role": "user", "content": [
        {"type": "server_tool_use", "id": "x", "name": "web_search", "input": {}}
    ]}]);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("server_tool_use") && message.contains("mock"),
        "{message}"
    );
}

#[tokio::test]
async fn body_log_records_the_openai_request() {
    let dir = tempfile::tempdir().unwrap();
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), &extra)).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let mut entry = None;
    for _ in 0..100 {
        // The response file lands before the meta that closes the entry, and
        // the meta exists from the start; only an outcome marks it finished.
        let finished = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| {
                std::fs::read(p.join("meta.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .is_some_and(|m| m.get("outcome").is_some())
            });
        if finished.is_some() {
            entry = finished;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let entry = entry.expect("a finished body log entry");
    let request = std::fs::read(entry.join("request.json")).unwrap();
    assert_eq!(
        request,
        upstream.last().body.to_vec(),
        "request.json is what went upstream"
    );
    let meta: Value =
        serde_json::from_slice(&std::fs::read(entry.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["path"], "/v1/chat/completions");
    assert_eq!(meta["backend"], "mock");
    assert_eq!(meta["outcome"], "complete");
    let response: Value =
        serde_json::from_slice(&std::fs::read(entry.join("response.json")).unwrap()).unwrap();
    assert_eq!(
        response["object"], "chat.completion",
        "response is the backend's own document"
    );
}

#[tokio::test]
async fn client_disconnect_mid_stream_leaves_the_router_healthy() {
    let upstream = MockUpstream::start(|_| {
        let mut frames = vec![chunk(json!({"role": "assistant", "content": "a"}), None)];
        frames.extend((0..20).map(|i| chunk(json!({"content": format!("{i}")}), None)));
        frames.extend(usage_and_done(1, 21));
        sse_response(frames, Duration::from_millis(50))
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    let mut stream = res.bytes_stream();
    stream.next().await.unwrap().unwrap();
    drop(stream);

    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let text = res.text().await.unwrap();
    assert_eq!(
        events(&text).last().map(|(e, _)| e.as_str()),
        Some("message_stop"),
        "{text}"
    );
    let health: Value = router
        .get("/healthz")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
}

#[tokio::test]
async fn a_document_answer_to_a_streaming_request_is_still_translated() {
    let upstream = MockUpstream::start(|_| {
        completion(
            json!({"role": "assistant", "content": "no stream here"}),
            "stop",
        )
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.headers()["content-type"],
        "text/event-stream",
        "the client asked for events and can only read events"
    );
    let text = res.text().await.unwrap();
    let all = events(&text);
    assert_eq!(
        all.first().map(|(e, _)| e.as_str()),
        Some("message_start"),
        "{text}"
    );
    assert_eq!(
        all.last().map(|(e, _)| e.as_str()),
        Some("message_stop"),
        "{text}"
    );
    assert!(
        all.iter()
            .any(|(e, d)| e == "content_block_delta" && d["delta"]["text"] == "no stream here"),
        "{text}"
    );
    let (_, delta) = all.iter().find(|(e, _)| e == "message_delta").unwrap();
    assert_eq!(
        delta["usage"],
        json!({"input_tokens": 5, "output_tokens": 7})
    );
}

#[tokio::test]
async fn a_role_only_chunk_leaves_the_first_byte_timeout_running() {
    let upstream = MockUpstream::start(|_| {
        let role = futures_util::stream::iter([Ok::<_, std::io::Error>(chunk(
            json!({"role": "assistant", "content": ""}),
            None,
        ))]);
        let answer = futures_util::stream::once(async {
            tokio::time::sleep(Duration::from_millis(600)).await;
            let mut frames = vec![chunk(json!({"content": "late"}), Some("stop"))];
            frames.extend(usage_and_done(5, 7));
            Ok(frames.concat())
        });
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(role.chain(answer)))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(
        &upstream.url(),
        "[upstream]\nstream_first_byte_timeout = \"5s\"\nstream_idle_timeout = \"150ms\"\n",
    ))
    .await;
    let body = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!body.contains("stream_idle_timeout"), "{body}");
    assert!(body.contains("late"), "{body}");
}

#[tokio::test]
async fn body_log_marks_a_client_that_left_before_a_buffered_answer() {
    let dir = tempfile::tempdir().unwrap();
    let upstream = MockUpstream::start(|_| {
        // A backend that takes longer than the client is willing to wait.
        let slow = futures_util::stream::once(async {
            tokio::time::sleep(Duration::from_millis(1500)).await;
            Ok::<_, std::io::Error>(json!({"choices": [{"message": {"role": "assistant", "content": "late"}, "finish_reason": "stop"}]}).to_string())
        });
        Response::builder()
            .status(200)
            .header("content-type", "application/json")
            .body(Body::from_stream(slow))
            .unwrap()
    })
    .await;
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), &extra)).await;
    let gone = router
        .post("/v1/messages", &claude_code_request(false))
        .timeout(Duration::from_millis(300))
        .send()
        .await;
    assert!(gone.is_err(), "the client gave up first");

    let mut outcome = None;
    for _ in 0..150 {
        if let Some(found) = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().path())
            .find_map(|p| {
                let meta: Value =
                    serde_json::from_slice(&std::fs::read(p.join("meta.json")).ok()?).ok()?;
                meta.get("outcome").map(|o| o.as_str().unwrap().to_owned())
            })
        {
            outcome = Some(found);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(outcome.as_deref(), Some("client_disconnected"));
}

#[tokio::test]
async fn an_image_read_by_a_tool_reaches_the_model() {
    let upstream = MockUpstream::start(|_| {
        completion(
            json!({"role": "assistant", "content": "a blue square"}),
            "stop",
        )
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let mut body = messages_body("qwen");
    body["messages"] = json!([
        {"role": "user", "content": "read shape.png"},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "shape.png"}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}
        ]}]}
    ]);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    let messages = sent["messages"].as_array().unwrap();
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "toolu_1");
    assert!(messages[2]["content"].as_str().unwrap().contains("image"));
    assert_eq!(messages[3]["role"], "user");
    assert_eq!(
        messages[3]["content"][1]["image_url"]["url"],
        "data:image/png;base64,AAAA"
    );
}

#[tokio::test]
async fn a_pdf_read_by_a_tool_becomes_a_note_instead_of_killing_the_turn() {
    let upstream = MockUpstream::start(|_| {
        completion(
            json!({"role": "assistant", "content": "I cannot read PDFs here"}),
            "stop",
        )
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let mut body = messages_body("qwen");
    body["messages"] = json!([
        {"role": "user", "content": "read secret.pdf"},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "secret.pdf"}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": [
            {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0xLjQK"}}
        ]}]}
    ]);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    let tool = &sent["messages"][2];
    assert_eq!(tool["role"], "tool");
    let note = tool["content"].as_str().unwrap();
    assert!(
        note.contains("application/pdf") && note.contains("omitted"),
        "{note}"
    );
}

#[tokio::test]
async fn a_tool_offered_in_a_system_message_reaches_the_backend() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let mut body = messages_body("qwen");
    body["tools"] = json!([
        {"name": "Read", "input_schema": {"type": "object", "properties": {}}},
        {"name": "mcp__docs__guide", "input_schema": {"type": "object", "properties": {}}, "defer_loading": true}
    ]);
    // As Claude Code 2.1.358 sends an MCP server's tools at the first turn.
    body["messages"] = json!([
        {"role": "user", "content": [{"type": "text", "text": "hi"}]},
        {"role": "system", "content": [
            {"type": "text", "text": "# Environment"},
            {"type": "tool_addition", "tool": {"type": "tool_reference", "name": "mcp__docs__guide"}, "cache_control": {"type": "ephemeral"}}
        ]}
    ]);

    let res = router.post("/v1/messages", &body).send().await.unwrap();

    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    assert_eq!(
        sent["messages"],
        json!([{"role": "user", "content": "hi"}, {"role": "system", "content": "# Environment"}])
    );
    assert_eq!(sent["tools"][1]["function"]["name"], "mcp__docs__guide");
}

#[tokio::test]
async fn an_openai_backend_is_not_sent_the_tools_its_model_drops() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let config = config_with_openai_backend(
        &upstream.url(),
        "drop_tools = [\"mcp__browser__*\", \"Workflow\"]",
    );
    let router = TestRouter::start(&config).await;
    for (model, offered) in [
        ("other", &["Read"][..]),
        (
            "qwen",
            &[
                "Read",
                "Workflow",
                "mcp__browser__click",
                "mcp__browser__open",
            ],
        ),
    ] {
        let res = router
            .post("/v1/messages", &tools_body(model))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{model}");
        let sent = upstream.last().json();
        let names: Vec<&str> = sent["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, offered, "{model}");
        assert_eq!(
            sent["messages"],
            json!([{"role": "user", "content": "hi"}, {"role": "system", "content": "# Environment"}]),
            "{model}"
        );
    }
}

#[tokio::test]
async fn an_openai_backend_is_sent_neither_tools_nor_a_choice_when_every_tool_is_dropped() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let config = config_with_openai_backend(&upstream.url(), "drop_tools = [\"*\"]");
    let router = TestRouter::start(&config).await;
    let mut body = tools_body("other");
    body["tool_choice"] = json!({"type": "any"});
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    assert_eq!(sent.get("tools"), None);
    assert_eq!(sent.get("tool_choice"), None);
}

#[tokio::test]
async fn deferred_tools_loaded_by_tool_search_reach_the_backend() {
    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "ok"}), "stop"))
            .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let mut body = messages_body("qwen");
    body["tools"] = json!([
        {"name": "ToolSearch", "input_schema": {"type": "object", "properties": {"query": {"type": "string"}}}},
        {"name": "DeferredToolPlaceholder", "input_schema": {"type": "object", "properties": {}}, "defer_loading": true},
        {"name": "mcp__dummy__kernel_repos", "description": "List kernel repositories", "input_schema": {"type": "object", "properties": {}}, "defer_loading": true}
    ]);
    body["messages"] = json!([
        {"role": "user", "content": "list kernel repos"},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "ToolSearch", "input": {"query": "kernel repos"}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": [
            {"type": "tool_reference", "tool_name": "mcp__dummy__kernel_repos"}
        ]}]}
    ]);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    let tool = &sent["messages"][2];
    assert_eq!(tool["role"], "tool");
    let content = tool["content"].as_str().unwrap();
    assert!(
        content.contains("<function>{\"description\":\"List kernel repositories\",\"name\":\"mcp__dummy__kernel_repos\""),
        "{content}"
    );
    let names: Vec<&str> = sent["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["ToolSearch", "mcp__dummy__kernel_repos"]);
}

#[tokio::test]
async fn anthropic_kind_never_translates() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["echo"]["path"], "/v1/messages");
    assert_eq!(
        body["echo"]["body"]["future_field"],
        json!({"nested": [1, 2, 3]})
    );
}

#[tokio::test]
async fn grok_shaped_origin_translates_messages_and_stream() {
    let upstream = MockUpstream::start(|req| {
        if req.path_and_query.starts_with("/v1/models") {
            json_response(
                200,
                json!({
                    "object": "list",
                    "data": [{"id": "grok-4", "object": "model", "created": 1}]
                }),
            )
        } else if req.json()["stream"] == true {
            sse_response(
                vec![
                    chunk(json!({"role": "assistant", "content": "hi"}), None),
                    chunk(json!({}), Some("stop")),
                ],
                Duration::from_millis(1),
            )
        } else {
            completion(json!({"role": "assistant", "content": "ok"}), "stop")
        }
    })
    .await;
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"

[backends.grok]
kind = "openai"
url = "{url}"
credential = {{ kind = "static", value = "xai-oauth-token" }}

[[models]]
id = "grok"
backend = "grok"
upstream_model = "grok-4"
display_name = "Grok"
"#,
        url = upstream.url()
    );
    let router = TestRouter::start(&config).await;

    let mut body = claude_code_request(false);
    body["model"] = json!("grok");
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    let received = upstream.last();
    assert_eq!(received.path_and_query, "/v1/chat/completions");
    assert_eq!(
        received.header("authorization"),
        Some("Bearer xai-oauth-token")
    );
    assert_eq!(received.json()["model"], "grok-4");

    let mut streamed = claude_code_request(true);
    streamed["model"] = json!("grok");
    let res = router.post("/v1/messages", &streamed).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let text = res.text().await.unwrap();
    let frames = events(&text);
    assert!(
        frames
            .iter()
            .any(|(event, data)| event == "content_block_delta" && data["delta"]["text"] == "hi"),
        "{frames:?}"
    );
}

/// Concurrent misses on the live model list share one fetch instead of
/// each asking the backend.
#[tokio::test]
async fn concurrent_live_model_misses_fetch_once() {
    let upstream = MockUpstream::start(|req| {
        if req.path_and_query.starts_with("/v1/models") {
            std::thread::sleep(Duration::from_millis(200));
            json_response(
                200,
                json!({"object": "list", "data": [{"id": "grok-4", "object": "model"}]}),
            )
        } else {
            completion(json!({"role": "assistant", "content": "ok"}), "stop")
        }
    })
    .await;
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"

[backends.grok]
kind = "openai"
url = "{url}"
live_models = true
credential = {{ kind = "static", value = "k" }}
"#,
        url = upstream.url()
    );
    let router = TestRouter::start(&config).await;
    let calls = (0..5).map(|_| router.get("/v1/models").send());
    for res in futures_util::future::join_all(calls).await {
        assert_eq!(res.unwrap().status(), 200);
    }
    let fetched = upstream
        .received()
        .iter()
        .filter(|r| r.path_and_query.starts_with("/v1/models"))
        .count();
    assert_eq!(fetched, 1);
}

#[tokio::test]
async fn a_live_list_refused_for_want_of_a_header_is_asked_for_again_with_it() {
    // A gateway that answers nothing, the model list included, to a request
    // that does not say which session it belongs to.
    let upstream = MockUpstream::start(|req| {
        if req.header("x-session-id").is_none() {
            json_response(400, json!({"error": {"message": "missing session"}}))
        } else if req.path_and_query.starts_with("/v1/models") {
            json_response(
                200,
                json!({"object": "list", "data": [{"id": "live-x", "object": "model"}]}),
            )
        } else {
            completion(json!({"role": "assistant", "content": "ok"}), "stop")
        }
    })
    .await;
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"

[backends.gateway]
kind = "openai"
url = "{url}"
live_models = true
credential = {{ kind = "static", value = "k" }}
headers = {{ "x-session-id" = "cc-{{header:x-claude-code-session-id}}" }}
"#,
        url = upstream.url()
    );
    let router = TestRouter::start(&config).await;
    let body = json!({"model": "live-x", "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}]});
    let pulls = || {
        upstream
            .received()
            .iter()
            .filter(|r| r.path_and_query.starts_with("/v1/models"))
            .count()
    };

    // Nothing to read the session from: the list cannot be had.
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 404);
    assert_eq!(pulls(), 1);

    // The refusal says nothing about a request that can name its session.
    let res = router
        .post("/v1/messages", &body)
        .header("x-claude-code-session-id", "s-1")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    assert_eq!(pulls(), 2);

    // That list serves every request for as long as it is kept, whatever
    // the session and whether or not the request names one.
    let res = router
        .post("/v1/messages", &body)
        .header("x-claude-code-session-id", "s-2")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let res = router.get("/v1/models").send().await.unwrap();
    let list: Value = res.json().await.unwrap();
    assert_eq!(list["data"][0]["id"], "live-x");
    assert_eq!(pulls(), 2);
}

#[tokio::test]
async fn live_models_publishes_openai_identity_and_routes() {
    let upstream = MockUpstream::start(|req| {
        if req.path_and_query.starts_with("/v1/models") {
            json_response(
                200,
                json!({
                    "object": "list",
                    "data": [{
                        "id": "grok-4",
                        "object": "model",
                        "created": 1700000000,
                        "owned_by": "xai",
                        "context_length": 500000,
                        "capabilities": {
                            "reasoning_effort": ["low", "high"],
                            "default_reasoning_effort": "high"
                        }
                    }]
                }),
            )
        } else {
            completion(json!({"role": "assistant", "content": "ok"}), "stop")
        }
    })
    .await;
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"

[backends.grok]
kind = "openai"
url = "{url}"
live_models = true
credential = {{ kind = "static", value = "xai-oauth-token" }}
"#,
        url = upstream.url()
    );
    let router = TestRouter::start(&config).await;

    let res = router.get("/v1/models").send().await.unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    let list: Value = res.json().await.unwrap();
    assert_eq!(list["data"][0]["id"], "grok-4");
    assert_eq!(list["data"][0]["type"], "model");
    assert_eq!(list["data"][0]["display_name"], "grok-4");
    assert_eq!(list["data"][0]["context_window"], 500000);
    assert_eq!(list["data"][0]["runtime"]["max_input_tokens"], 500000);
    assert_eq!(list["data"][0]["runtime"]["default_effort"], "high");
    let one = router.get("/v1/models/grok-4").send().await.unwrap();
    assert_eq!(one.status(), 200);
    let one: Value = one.json().await.unwrap();
    assert_eq!(one["context_window"], 500000);

    let res = router
        .post("/v1/messages", &json!({"model": "grok-4", "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "{}", res.text().await.unwrap());
    let received = upstream.last();
    assert_eq!(received.path_and_query, "/v1/chat/completions");
    assert_eq!(received.json()["model"], "grok-4");
    assert_eq!(
        received.header("authorization"),
        Some("Bearer xai-oauth-token")
    );
}

/// LM Studio serving a model without vision.
const LM_STUDIO_NO_IMAGES: &str =
    r#"{"error":"Model does not support images. Please use a model that does."}"#;

#[tokio::test]
async fn an_openai_backends_refusal_of_images_is_worded_for_the_client() {
    for (status, stream) in [
        (400, true),
        (400, false),
        (500, true),
        (200, true),
        (200, false),
    ] {
        let upstream = refusing(status, LM_STUDIO_NO_IMAGES).await;
        let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
        let mut request = claude_code_request(stream);
        request["model"] = json!("claude-haiku-4-5");
        let case = format!("HTTP {status}, stream {stream}");
        assert_images_refused(&router, &request, &case).await;
    }
}

#[tokio::test]
async fn a_threaded_request_for_an_openai_backend_is_refused_without_it() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let mut request = claude_code_request(true);
    request["thread"] = json!({"type": "create"});
    let model = request["model"].as_str().unwrap();
    assert_thread_refused(router.post("/v1/messages", &request), model, "create").await;
    assert!(upstream.received().is_empty());
}

#[tokio::test]
async fn a_streamed_refusal_of_images_keeps_the_backends_words() {
    let upstream = MockUpstream::start(|_| {
        sse_response(
            vec![frame(&json!({"error": {"message": "Model does not support images. Please use a model that does."}}))],
            Duration::ZERO,
        )
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let text = res.text().await.unwrap();
    let all = events(&text);
    let (name, event) = all.last().unwrap();
    assert_eq!(name, "error");
    assert_eq!(event["error"]["type"], "invalid_request_error");
    assert_eq!(
        event["error"]["message"],
        "Model does not support images. Please use a model that does."
    );
}

/// The events a streaming client gets for `frames`, which end cleanly.
async fn streamed(frames: Vec<String>) -> Vec<(String, Value)> {
    let upstream = MockUpstream::start(move |_| sse_response(frames.clone(), Duration::ZERO)).await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    events(&res.text().await.unwrap())
}

/// The message is not closed in any way a client could take for its end, and
/// one `error` event saying `reason` comes last.
fn assert_unfinished(all: &[(String, Value)], reason: &str) {
    let (last, data) = all.last().expect("at least the error");
    assert_eq!(last, "error", "{all:?}");
    assert_eq!(data["error"]["type"], "api_error");
    let message = data["error"]["message"].as_str().unwrap();
    assert!(message.contains(reason), "{message}");
    for (event, _) in &all[..all.len() - 1] {
        assert!(
            ![
                "error",
                "content_block_stop",
                "message_delta",
                "message_stop"
            ]
            .contains(&event.as_str()),
            "{all:?}"
        );
    }
}

fn half_a_call() -> Vec<String> {
    vec![
        chunk(
            json!({"role": "assistant", "tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "Read", "arguments": ""}}]}),
            None,
        ),
        chunk(
            json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"path\": \"/tm"}}]}),
            None,
        ),
    ]
}

#[tokio::test]
async fn an_answer_cut_short_reaches_the_client_as_an_error() {
    let text = vec![chunk(json!({"role": "assistant", "content": "hi"}), None)];
    assert_unfinished(&streamed(text).await, "ended the stream early");

    let call = streamed(half_a_call()).await;
    assert!(
        call.iter()
            .any(|(_, data)| data["delta"]["partial_json"] == "{\"path\": \"/tm"),
        "{call:?}"
    );
    assert_unfinished(&call, "ended the stream early");

    for nothing in [vec![], vec![": keep-alive\n\n".to_owned()]] {
        let all = streamed(nothing).await;
        assert_eq!(all.len(), 1, "{all:?}");
        assert_unfinished(&all, "without a response");
    }
}

#[tokio::test]
async fn an_answer_with_either_ending_reaches_the_client_whole() {
    let hi = || chunk(json!({"role": "assistant", "content": "hi"}), None);
    for (frames, reason) in [
        (vec![hi(), chunk(json!({}), Some("length"))], "max_tokens"),
        (vec![hi(), "data: [DONE]\n\n".to_owned()], "end_turn"),
        (vec![hi(), chunk(json!({}), Some("novel"))], "end_turn"),
    ] {
        let all = streamed(frames).await;
        assert_eq!(all.last().unwrap().0, "message_stop", "{all:?}");
        let (_, delta) = all.iter().find(|(e, _)| e == "message_delta").unwrap();
        assert_eq!(delta["delta"]["stop_reason"], reason, "{all:?}");
    }
}

#[tokio::test]
async fn an_answer_the_backend_aborted_is_an_error() {
    let mut frames = vec![
        chunk(json!({"role": "assistant", "content": "hi"}), None),
        chunk(json!({}), Some("abort")),
    ];
    frames.extend(usage_and_done(5, 7));
    assert_unfinished(&streamed(frames).await, "aborted the answer");

    let mut frames = half_a_call();
    frames.push(chunk(json!({}), Some("abort")));
    frames.extend(usage_and_done(5, 7));
    assert_unfinished(&streamed(frames).await, "aborted the answer");

    let upstream =
        MockUpstream::start(|_| completion(json!({"role": "assistant", "content": "hi"}), "abort"))
            .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &claude_code_request(false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "api_error");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("aborted the answer"), "{message}");

    // The document answers a request for a stream.
    let text = router
        .post("/v1/messages", &claude_code_request(true))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let all = events(&text);
    assert_eq!(all.last().unwrap().0, "error", "{text}");
    assert!(!text.contains("message_stop"), "{text}");
}
