use bytes::Bytes;
use futures_util::StreamExt;
use http::StatusCode;
use serde_json::{Value, json};

use super::*;
use crate::anthropic::DecodeError;
use crate::body_field::{BodyEdits, BodyField};
use crate::config::BackendKind;
use crate::openai::ResponseError;

fn chunk(delta: Value, finish: Option<&str>) -> String {
    let body = json!({"id": "chatcmpl-1", "model": "qwen", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    format!("data: {body}\n\n")
}

async fn translate(chunks: Vec<Result<&'static str, std::io::Error>>) -> String {
    let inner = futures_util::stream::iter(chunks.into_iter().map(|c| c.map(Bytes::from)));
    let mut out = String::new();
    let mut translator = Translator::new(inner, "fallback", "mock", Default::default());
    while let Some(item) = translator.next().await {
        out.push_str(std::str::from_utf8(&item.unwrap()).unwrap());
    }
    out
}

fn events(sse: &str) -> Vec<String> {
    sse.split("\n\n")
        .filter(|f| !f.is_empty())
        .map(|f| {
            f.lines()
                .next()
                .unwrap()
                .trim_start_matches("event: ")
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn frames_split_across_chunks_come_out_as_anthropic_events() {
    let first = chunk(json!({"role": "assistant", "content": "Hel"}), None);
    let (head, tail) = first.split_at(20);
    let rest = chunk(json!({"content": "lo"}), Some("stop"));
    let chunks: Vec<&'static str> = vec![
        Box::leak(head.to_owned().into_boxed_str()),
        Box::leak(tail.to_owned().into_boxed_str()),
        Box::leak(rest.into_boxed_str()),
        "data: [DONE]\n\n",
    ];
    let out = translate(chunks.into_iter().map(Ok).collect()).await;
    assert_eq!(
        events(&out),
        [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop"
        ]
    );
    assert!(
        out.contains(r#""text":"Hel"}"#) && out.contains(r#""text":"lo"}"#),
        "{out}"
    );
}

#[tokio::test]
async fn transport_failure_becomes_one_error_event_then_silence() {
    let first = Box::leak(chunk(json!({"content": "partial"}), None).into_boxed_str());
    let out = translate(vec![
        Ok(first),
        Err(std::io::Error::other("connection reset")),
        Ok("data: [DONE]\n\n"),
    ])
    .await;
    let names = events(&out);
    assert_eq!(names.last().map(String::as_str), Some("error"), "{out}");
    assert_eq!(names.iter().filter(|n| *n == "error").count(), 1);
    assert!(!out.contains("message_stop"));
    assert!(
        out.contains("[backend mock]") && out.contains("connection reset"),
        "{out}"
    );
}

#[tokio::test]
async fn malformed_frame_becomes_an_error_event() {
    let out = translate(vec![Ok("data: {not json\n\n"), Ok("data: [DONE]\n\n")]).await;
    assert_eq!(events(&out), ["error"], "{out}");
    assert!(out.contains("[backend mock]"), "{out}");
}

#[tokio::test]
async fn end_of_input_without_done_closes_the_message() {
    let first = Box::leak(chunk(json!({"content": "x"}), Some("stop")).into_boxed_str());
    let out = translate(vec![Ok(first)]).await;
    assert_eq!(
        events(&out).last().map(String::as_str),
        Some("message_stop"),
        "{out}"
    );
}

#[tokio::test]
async fn empty_input_is_an_error_event() {
    let out = translate(vec![]).await;
    assert_eq!(events(&out), ["error"], "{out}");
}

#[test]
fn request_round_trips_through_the_ir() {
    let body = json!({
        "model": "m", "max_tokens": 5, "stream": true,
        "system": [{"type": "text", "text": "sys"}],
        "messages": [{"role": "user", "content": "hi"}],
        "metadata": {"user_id": "u"}
    });
    let out: Value = serde_json::from_slice(
        &request(
            &serde_json::to_vec(&body).unwrap(),
            "m",
            &Default::default(),
            &Default::default(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        out,
        json!({
            "model": "m",
            "messages": [{"role": "system", "content": "sys"}, {"role": "user", "content": "hi"}],
            "max_tokens": 5,
            "user": "u",
            "stream": true,
            "stream_options": {"include_usage": true}
        })
    );
    assert_eq!(
        request(b"[]", "m", &Default::default(), &Default::default()),
        Err(DecodeError::NotAnObject)
    );
}

#[test]
fn configured_fields_are_set_in_the_translated_body() {
    let body = json!({
        "model": "m", "max_tokens": 5,
        "messages": [{"role": "user", "content": "hi"}],
        "metadata": {"user_id": "u"}
    });
    let fields = [
        BodyField {
            path: vec!["extraData".into(), "sessionId".into()],
            value: json!("s-1"),
        },
        BodyField {
            path: vec!["user".into()],
            value: json!("gateway-user"),
        },
    ];
    let out: Value = serde_json::from_slice(
        &request(
            &serde_json::to_vec(&body).unwrap(),
            "up",
            &Default::default(),
            &BodyEdits {
                set: &fields,
                ..Default::default()
            },
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        out,
        json!({
            "model": "up",
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 5,
            "user": "gateway-user",
            "stream": false,
            "extraData": {"sessionId": "s-1"}
        }),
        "set in the Chat Completions body, over what the translation wrote"
    );
}

#[test]
fn response_round_trips_through_the_ir() {
    let body = json!({"id": "chatcmpl-2", "choices": [{"message": {"role": "assistant", "content": "yo"}, "finish_reason": "stop"}], "usage": {"prompt_tokens": 1, "completion_tokens": 2}});
    let out: Value =
        serde_json::from_slice(&response(&serde_json::to_vec(&body).unwrap(), "fallback").unwrap())
            .unwrap();
    assert_eq!(out["model"], "fallback");
    assert_eq!(out["content"], json!([{"type": "text", "text": "yo"}]));
    assert_eq!(out["stop_reason"], "end_turn");
    assert_eq!(out["usage"], json!({"input_tokens": 1, "output_tokens": 2}));
    let error = response(br#"{"error": {"message": "boom"}}"#, "m");
    assert!(
        matches!(error, Err(ResponseError::Backend(ref m)) if m.message == "boom"),
        "{error:?}"
    );
}

/// LM Studio refusing a prompt over its context.
const LM_STUDIO_OVERFLOW: &str = r#"{"error":"Engine protocol predict request returned 400: {\"error\":{\"code\":400,\"message\":\"request (60016 tokens) exceeds the available context size (8192 tokens), try increasing it\",\"type\":\"exceed_context_size_error\",\"n_prompt_tokens\":60016,\"n_ctx\":8192}}"}"#;

/// vLLM's Messages endpoint refusing a prompt over the context window.
const VLLM_OVERFLOW: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"This model's maximum context length is 8192 tokens. However, your prompt contains 9000 input tokens, which exceeds this limit even without any output tokens. Please reduce the length of the input prompt."}}"#;

/// The status and the document of a reply the router wrote.
fn written(reply: Option<Reply>) -> (StatusCode, Value) {
    match reply {
        Some(Reply {
            status,
            body: ReplyBody::Written(body),
        }) => (status, serde_json::from_slice(&body).unwrap()),
        other => panic!("not a written reply: {other:?}"),
    }
}

#[test]
fn an_openai_backends_overflow_is_answered_400_with_the_sized_wording() {
    for status in [400, 413, 500, 503] {
        let status = StatusCode::from_u16(status).unwrap();
        let refusal = refusal(
            BackendKind::OpenAi,
            status,
            LM_STUDIO_OVERFLOW.as_bytes(),
            "rtr_1",
        );
        assert!(refusal.failure.kind.overflow().is_some());
        let (answered, document) = written(refusal.reply);
        assert_eq!(answered, StatusCode::BAD_REQUEST, "{status}");
        assert_eq!(document["error"]["type"], "invalid_request_error");
        assert!(
            document["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with("prompt is too long: 60016 tokens > 8192 maximum (Engine protocol"),
            "{document}"
        );
        assert_eq!(document["request_id"], "rtr_1");
    }
}

#[test]
fn an_openai_backends_other_failures_keep_their_status() {
    let (status, document) = written(
        refusal(
            BackendKind::OpenAi,
            StatusCode::UNAUTHORIZED,
            br#"{"error": {"message": "bad key", "type": "invalid_request_error"}}"#,
            "rtr_1",
        )
        .reply,
    );
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(document["type"], "error");
    assert_eq!(document["error"]["type"], "authentication_error");
    assert_eq!(document["error"]["message"], "bad key");
    assert_eq!(document["request_id"], "rtr_1");

    let (status, document) = written(
        refusal(
            BackendKind::OpenAi,
            StatusCode::SERVICE_UNAVAILABLE,
            b"<html>gateway</html>",
            "rtr_2",
        )
        .reply,
    );
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(document["error"]["type"], "api_error");
    assert_eq!(document["error"]["message"], "<html>gateway</html>");
}

#[test]
fn an_anthropic_backends_overflow_is_reworded_and_answered_400() {
    let reply = refusal(
        BackendKind::Anthropic,
        StatusCode::INTERNAL_SERVER_ERROR,
        VLLM_OVERFLOW.as_bytes(),
        "rtr_1",
    )
    .reply
    .unwrap();
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    let ReplyBody::Reworded(body) = reply.body else {
        panic!("{:?}", reply.body);
    };
    let document: Value = serde_json::from_slice(&body).unwrap();
    assert!(
        document["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("prompt is too long: 9000 tokens > 8192 maximum (This model's"),
        "{document}"
    );
    assert_eq!(
        document.get("request_id"),
        None,
        "the backend's fields only"
    );

    let worded = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 9000 tokens > 8192 maximum (This model's maximum context length is 8192 tokens.)"}}"#;
    assert_eq!(
        refusal(
            BackendKind::Anthropic,
            StatusCode::INTERNAL_SERVER_ERROR,
            worded.as_bytes(),
            "rtr_1",
        )
        .reply,
        Some(Reply {
            status: StatusCode::BAD_REQUEST,
            body: ReplyBody::AsSent,
        }),
        "a message already worded goes out as it came, on a 400"
    );
}

#[test]
fn a_refusal_of_images_is_left_to_the_caller_on_a_400() {
    for (kind, raw) in [
        (
            BackendKind::OpenAi,
            r#"{"error":"Model does not support images. Please use a model that does."}"#,
        ),
        (
            BackendKind::Anthropic,
            r#"{"type":"error","error":{"type":"api_error","message":"m is not a multimodal model"}}"#,
        ),
    ] {
        assert_eq!(
            refusal(
                kind,
                StatusCode::INTERNAL_SERVER_ERROR,
                raw.as_bytes(),
                "rtr_1"
            )
            .reply,
            Some(Reply {
                status: StatusCode::BAD_REQUEST,
                body: ReplyBody::ForClient,
            }),
            "{kind:?}"
        );
    }
}

#[test]
fn other_anthropic_errors_and_every_passthrough_response_are_left_to_relay_as_sent() {
    for (status, raw) in [
        (
            429,
            r#"{"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}"#,
        ),
        (
            400,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
        ),
        (500, "This model's maximum context length is 8192 tokens."),
    ] {
        let status = StatusCode::from_u16(status).unwrap();
        let refusal = refusal(BackendKind::Anthropic, status, raw.as_bytes(), "rtr_1");
        assert_eq!(refusal.reply, None, "{raw}");
    }

    let passthrough = refusal(
        BackendKind::Passthrough,
        StatusCode::INTERNAL_SERVER_ERROR,
        VLLM_OVERFLOW.as_bytes(),
        "rtr_1",
    );
    assert_eq!(passthrough.reply, None);
    assert!(
        passthrough.failure.kind.overflow().is_some(),
        "decoded all the same"
    );
}

#[tokio::test]
async fn a_transport_error_ends_the_stream_at_once() {
    let first = Box::leak(chunk(json!({"content": "x"}), None).into_boxed_str());
    let inner = futures_util::stream::iter(vec![
        Ok(Bytes::from(first as &str)),
        Err(std::io::Error::other("reset")),
        Err(std::io::Error::other("still broken")),
    ]);
    let mut translator = Translator::new(inner, "m", "mock", Default::default());
    let mut items = 0;
    let mut out = String::new();
    while let Some(item) = translator.next().await {
        items += 1;
        out.push_str(std::str::from_utf8(&item.unwrap()).unwrap());
        assert!(items <= 2, "kept polling a failed stream");
    }
    assert_eq!(
        events(&out).last().map(String::as_str),
        Some("error"),
        "{out}"
    );
}

#[tokio::test]
async fn event_only_frames_are_keep_alives() {
    let first = Box::leak(chunk(json!({"content": "x"}), Some("stop")).into_boxed_str());
    let out = translate(vec![
        Ok(": comment\n\n"),
        Ok("event: ping\n\n"),
        Ok(first),
        Ok("event: ping\ndata: \n\n"),
        Ok("data: [DONE]\n\n"),
    ])
    .await;
    assert_eq!(
        events(&out).last().map(String::as_str),
        Some("message_stop"),
        "{out}"
    );
    assert!(!out.contains("error"), "{out}");
}

#[tokio::test]
async fn a_tool_call_without_a_name_is_an_error_not_a_silent_loss() {
    let first = Box::leak(
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "c", "function": {"arguments": "{}"}}]}),
            Some("tool_calls"),
        )
        .into_boxed_str(),
    );
    let out = translate(vec![Ok(first), Ok("data: [DONE]\n\n")]).await;
    assert_eq!(
        events(&out).last().map(String::as_str),
        Some("error"),
        "{out}"
    );
}

// ---- stream path and document path agree ----

use crate::ir::{Event, StopReason, Usage};

/// Folds Anthropic SSE text back into the document shape `encode_message`
/// produces, so both paths can be compared field by field.
fn document_from_sse(sse: &str) -> Value {
    let mut blocks: Vec<Value> = Vec::new();
    let mut message = json!({});
    let mut partial: std::collections::BTreeMap<u64, String> = Default::default();
    for frame in sse.split("\n\n").filter(|f| !f.is_empty()) {
        let data: Value = serde_json::from_str(
            frame
                .lines()
                .nth(1)
                .unwrap()
                .strip_prefix("data: ")
                .unwrap(),
        )
        .unwrap();
        match data["type"].as_str().unwrap() {
            "message_start" => message = data["message"].clone(),
            "content_block_start" => {
                assert_eq!(
                    data["index"].as_u64().unwrap() as usize,
                    blocks.len(),
                    "indexes are dense"
                );
                blocks.push(data["content_block"].clone());
            }
            "content_block_delta" => {
                let index = data["index"].as_u64().unwrap();
                let block = &mut blocks[index as usize];
                match data["delta"]["type"].as_str().unwrap() {
                    "thinking_delta" => {
                        let text = block["thinking"].as_str().unwrap().to_owned()
                            + data["delta"]["thinking"].as_str().unwrap();
                        block["thinking"] = json!(text);
                    }
                    "text_delta" => {
                        let text = block["text"].as_str().unwrap().to_owned()
                            + data["delta"]["text"].as_str().unwrap();
                        block["text"] = json!(text);
                    }
                    "input_json_delta" => partial
                        .entry(index)
                        .or_default()
                        .push_str(data["delta"]["partial_json"].as_str().unwrap()),
                    other => panic!("{other}"),
                }
            }
            "content_block_stop" => {}
            "message_delta" => {
                message["stop_reason"] = data["delta"]["stop_reason"].clone();
                message["usage"] = data["usage"].clone();
            }
            "message_stop" => {}
            other => panic!("unexpected {other} in {sse}"),
        }
    }
    for (index, json) in partial {
        blocks[index as usize]["input"] = serde_json::from_str(&json).unwrap_or(json!({}));
    }
    message["content"] = Value::Array(blocks);
    message
}

#[test]
fn streaming_and_document_paths_produce_the_same_message() {
    let cases: Vec<Vec<Event>> = vec![
        vec![
            Event::Start {
                id: "a".into(),
                model: "m".into(),
            },
            Event::ThinkingDelta("t1".into()),
            Event::ThinkingDelta("t2".into()),
            Event::TextDelta("x".into()),
            Event::ToolCallStart {
                index: 0,
                id: "c0".into(),
                name: "read".into(),
            },
            Event::ToolCallDelta {
                index: 0,
                arguments: "{\"p\":".into(),
            },
            Event::ToolCallStart {
                index: 1,
                id: "c1".into(),
                name: "bash".into(),
            },
            Event::ToolCallDelta {
                index: 1,
                arguments: "{}".into(),
            },
            Event::ToolCallDelta {
                index: 0,
                arguments: "1}".into(),
            },
            Event::Finish(StopReason::ToolUse),
            Event::Usage(Usage {
                input_tokens: 3,
                output_tokens: 4,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_reported: false,
                thinking_tokens: 0,
            }),
            Event::Done,
        ],
        vec![
            Event::Start {
                id: "b".into(),
                model: "m".into(),
            },
            Event::TextDelta("a".into()),
            Event::ToolCallStart {
                index: 0,
                id: "c".into(),
                name: "t".into(),
            },
            Event::TextDelta("b".into()),
            Event::ThinkingDelta("late".into()),
            Event::Finish(StopReason::EndTurn),
            Event::Done,
        ],
        vec![
            Event::Start {
                id: "c".into(),
                model: "m".into(),
            },
            Event::TextDelta("only text".into()),
            Event::Finish(StopReason::MaxTokens),
            Event::Done,
        ],
        vec![
            Event::Start {
                id: "d".into(),
                model: "m".into(),
            },
            Event::ToolCallStart {
                index: 0,
                id: "c".into(),
                name: "t".into(),
            },
            Event::Done,
        ],
    ];
    for events in cases {
        let mut sse = String::new();
        let mut encoder = crate::anthropic::StreamEncoder::new("fallback");
        for event in events.clone() {
            encoder.encode(event, &mut sse);
        }
        let streamed = document_from_sse(&sse);
        let folded: Value = serde_json::from_slice(&crate::anthropic::encode_message(
            &crate::ir::Message::from_events(events).unwrap(),
            "fallback",
        ))
        .unwrap();
        assert_eq!(streamed, folded, "{sse}");
    }
}
