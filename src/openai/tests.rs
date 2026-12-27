use serde_json::{Value, json};

use super::*;
use crate::ir::{
    Failure, FailureKind, Image, Overflow, Part, Request, RequestMessage, Role, Tool, ToolChoice,
};

fn request(messages: Vec<RequestMessage>) -> Request {
    Request {
        model: "m".into(),
        system: None,
        messages,
        tools: vec![],
        tool_choice: None,
        max_tokens: Some(100),
        temperature: None,
        top_p: None,
        stop: vec![],
        stream: false,
        user: None,
        reasoning_effort: None,
        disable_parallel_tool_calls: false,
    }
}

fn user(parts: Vec<Part>) -> RequestMessage {
    RequestMessage {
        role: Role::User,
        parts,
        reasoning: vec![],
    }
}

fn assistant(parts: Vec<Part>) -> RequestMessage {
    RequestMessage {
        role: Role::Assistant,
        parts,
        reasoning: vec![],
    }
}

fn encoded(request: &Request) -> Value {
    Value::Object(encode_request(request, &EncodeOptions::default()))
}

fn placed(request: &Request, placement: SystemPlacement) -> Value {
    let options = EncodeOptions {
        placement,
        ..Default::default()
    };
    Value::Object(encode_request(request, &options))
}

#[test]
fn text_only_messages_are_plain_strings() {
    let body = encoded(&request(vec![user(vec![Part::Text("hi".into())])]));
    assert_eq!(
        body,
        json!({"model": "m", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 100, "stream": false})
    );
}

#[test]
fn system_becomes_the_first_message() {
    let mut r = request(vec![user(vec![Part::Text("hi".into())])]);
    r.system = Some("be brief".into());
    assert_eq!(
        encoded(&r)["messages"],
        json!([{"role": "system", "content": "be brief"}, {"role": "user", "content": "hi"}])
    );
}

#[test]
fn tool_loop_history() {
    let r = request(vec![
        user(vec![Part::Text("read a.rs".into())]),
        assistant(vec![
            Part::Text("Reading".into()),
            Part::ToolUse {
                id: "toolu_1".into(),
                name: "read".into(),
                input: json!({"path": "a.rs"}),
            },
            Part::ToolUse {
                id: "toolu_2".into(),
                name: "bash".into(),
                input: json!({"cmd": "ls"}),
            },
        ]),
        user(vec![
            Part::ToolResult {
                tool_use_id: "toolu_1".into(),
                content: "fn main() {}".into(),
                images: vec![],
                is_error: false,
            },
            Part::ToolResult {
                tool_use_id: "toolu_2".into(),
                content: "a.rs".into(),
                images: vec![],
                is_error: false,
            },
            Part::Text("thanks".into()),
        ]),
        assistant(vec![Part::ToolUse {
            id: "toolu_3".into(),
            name: "read".into(),
            input: json!({}),
        }]),
    ]);
    assert_eq!(
        encoded(&r)["messages"],
        json!([
            {"role": "user", "content": "read a.rs"},
            {"role": "assistant", "content": "Reading", "tool_calls": [
                {"id": "toolu_1", "type": "function", "function": {"name": "read", "arguments": "{\"path\":\"a.rs\"}"}},
                {"id": "toolu_2", "type": "function", "function": {"name": "bash", "arguments": "{\"cmd\":\"ls\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "toolu_1", "content": "fn main() {}"},
            {"role": "tool", "tool_call_id": "toolu_2", "content": "a.rs"},
            {"role": "user", "content": "thanks"},
            {"role": "assistant", "tool_calls": [
                {"id": "toolu_3", "type": "function", "function": {"name": "read", "arguments": "{}"}}
            ]}
        ])
    );
}

#[test]
fn images_make_a_parts_array() {
    let r = request(vec![user(vec![
        Part::Text("what is this".into()),
        Part::Image {
            media_type: "image/png".into(),
            data: "AAAA".into(),
        },
    ])]);
    assert_eq!(
        encoded(&r)["messages"],
        json!([{"role": "user", "content": [
            {"type": "text", "text": "what is this"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
        ]}])
    );
}

#[test]
fn several_text_parts_are_joined() {
    let r = request(vec![assistant(vec![
        Part::Text("a".into()),
        Part::Text("b".into()),
    ])]);
    assert_eq!(
        encoded(&r)["messages"],
        json!([{"role": "assistant", "content": "a\n\nb"}])
    );
}

#[test]
fn tools_tool_choice_and_sampling() {
    let mut r = request(vec![user(vec![Part::Text("hi".into())])]);
    r.tools = vec![
        Tool {
            name: "read".into(),
            description: Some("Read".into()),
            parameters: json!({"type": "object"}),
        },
        Tool {
            name: "bare".into(),
            description: None,
            parameters: json!({"type": "object"}),
        },
    ];
    r.temperature = Some(0.5);
    r.top_p = Some(0.9);
    r.stop = vec!["END".into()];
    r.max_tokens = None;
    let with = |choice: Option<ToolChoice>| {
        let mut r = r.clone();
        r.tool_choice = choice;
        encoded(&r)
    };
    let body = with(Some(ToolChoice::Auto));
    assert_eq!(
        body["tools"],
        json!([
            {"type": "function", "function": {"name": "read", "description": "Read", "parameters": {"type": "object", "properties": {}}}},
            {"type": "function", "function": {"name": "bare", "parameters": {"type": "object", "properties": {}}}}
        ])
    );
    assert_eq!(body["tool_choice"], json!("auto"));
    assert_eq!(body["temperature"], json!(0.5));
    assert_eq!(body["top_p"], json!(0.9));
    assert_eq!(body["stop"], json!(["END"]));
    assert!(body.get("max_tokens").is_none());
    assert_eq!(
        with(Some(ToolChoice::Required))["tool_choice"],
        json!("required")
    );
    assert_eq!(with(Some(ToolChoice::None))["tool_choice"], json!("none"));
    assert_eq!(
        with(Some(ToolChoice::Tool("read".into())))["tool_choice"],
        json!({"type": "function", "function": {"name": "read"}})
    );
    assert!(with(None).get("tool_choice").is_none());
}

#[test]
fn streaming_asks_for_usage() {
    let mut r = request(vec![user(vec![Part::Text("hi".into())])]);
    r.stream = true;
    let body = encoded(&r);
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["stream_options"], json!({"include_usage": true}));
}

// ---- chunks ----

use crate::ir::{Event, StopReason, Usage};

fn chunk(delta: Value, finish: Option<&str>) -> String {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion.chunk", "created": 1, "model": "qwen",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]
    })
    .to_string()
}

fn start() -> Event {
    Event::Start {
        id: "chatcmpl-1".into(),
        model: "qwen".into(),
    }
}

#[test]
fn first_chunk_starts_the_message_once() {
    let mut d = ChunkDecoder::new();
    assert_eq!(
        d.decode(&chunk(json!({"role": "assistant", "content": ""}), None))
            .unwrap(),
        vec![start()]
    );
    assert_eq!(
        d.decode(&chunk(json!({"content": "Hi"}), None)).unwrap(),
        vec![Event::TextDelta("Hi".into())]
    );
}

#[test]
fn reasoning_fields_and_content_parts() {
    let mut d = ChunkDecoder::new();
    assert_eq!(
        d.decode(&chunk(json!({"reasoning_content": "think"}), None))
            .unwrap(),
        vec![start(), Event::ThinkingDelta("think".into())]
    );
    assert_eq!(
        d.decode(&chunk(json!({"reasoning": " more"}), None))
            .unwrap(),
        vec![Event::ThinkingDelta(" more".into())]
    );
    assert_eq!(
        d.decode(&chunk(
            json!({"content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]}),
            None
        ))
        .unwrap(),
        vec![Event::TextDelta("a".into()), Event::TextDelta("b".into())]
    );
    assert_eq!(
        d.decode(&chunk(
            json!({"content": null, "reasoning_content": null}),
            None
        ))
        .unwrap(),
        vec![]
    );
}

#[test]
fn tool_calls_stream_by_index() {
    let mut d = ChunkDecoder::new();
    assert_eq!(
        d.decode(&chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_a", "type": "function", "function": {"name": "read", "arguments": ""}}]}),
            None
        ))
        .unwrap(),
        vec![
            start(),
            Event::ToolCallStart {
                index: 0,
                id: "call_a".into(),
                name: "read".into()
            }
        ]
    );
    assert_eq!(
        d.decode(&chunk(
            json!({"tool_calls": [
                {"index": 0, "function": {"arguments": "{\"path\""}},
                {"index": 1, "id": "call_b", "function": {"name": "bash", "arguments": "{\"cmd\":"}}
            ]}),
            None
        ))
        .unwrap(),
        vec![
            Event::ToolCallDelta {
                index: 0,
                arguments: "{\"path\"".into()
            },
            Event::ToolCallStart {
                index: 1,
                id: "call_b".into(),
                name: "bash".into()
            },
            Event::ToolCallDelta {
                index: 1,
                arguments: "{\"cmd\":".into()
            },
        ]
    );
    assert_eq!(
        d.decode(&chunk(json!({}), Some("tool_calls"))).unwrap(),
        vec![Event::Finish(StopReason::ToolUse)]
    );
}

#[test]
fn tool_call_without_a_name_yet_is_held_until_it_arrives() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    assert_eq!(
        d.decode(&chunk(json!({"tool_calls": [{"index": 0, "id": "call_a", "function": {"arguments": "{\"a\":"}}]}), None))
            .unwrap(),
        vec![]
    );
    assert_eq!(
        d.decode(&chunk(
            json!({"tool_calls": [{"index": 0, "function": {"name": "read", "arguments": "1}"}}]}),
            None
        ))
        .unwrap(),
        vec![
            Event::ToolCallStart {
                index: 0,
                id: "call_a".into(),
                name: "read".into()
            },
            Event::ToolCallDelta {
                index: 0,
                arguments: "{\"a\":1}".into()
            },
        ]
    );
}

#[test]
fn missing_id_and_index_are_filled_in() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    let events = d
        .decode(&chunk(json!({"tool_calls": [{"function": {"name": "read", "arguments": "{}"}}, {"function": {"name": "bash", "arguments": "{}"}}]}), None))
        .unwrap();
    match &events[..] {
        [
            Event::ToolCallStart {
                index: 0,
                id: a,
                name: n1,
            },
            Event::ToolCallDelta { index: 0, .. },
            Event::ToolCallStart {
                index: 1,
                id: b,
                name: n2,
            },
            Event::ToolCallDelta { index: 1, .. },
        ] => {
            assert_eq!((n1.as_str(), n2.as_str()), ("read", "bash"));
            assert!(
                a.starts_with("call_") && b.starts_with("call_") && a != b,
                "{a} {b}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn finish_reasons_usage_done_and_errors() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    for (reason, expected) in [
        ("stop", StopReason::EndTurn),
        ("length", StopReason::MaxTokens),
        ("tool_calls", StopReason::ToolUse),
        ("content_filter", StopReason::Refusal),
        ("function_call", StopReason::ToolUse),
    ] {
        assert_eq!(
            d.decode(&chunk(json!({}), Some(reason))).unwrap(),
            vec![Event::Finish(expected)],
            "{reason}"
        );
    }
    let usage_only = json!({"id": "chatcmpl-1", "object": "chat.completion.chunk", "model": "qwen", "choices": [],
        "usage": {"prompt_tokens": 12, "completion_tokens": 34, "total_tokens": 46}});
    assert_eq!(
        d.decode(&usage_only.to_string()).unwrap(),
        vec![Event::Usage(Usage {
            input_tokens: 12,
            output_tokens: 34,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_reported: false,
            thinking_tokens: 0,
        })]
    );
    assert_eq!(d.decode("[DONE]").unwrap(), vec![Event::Done]);
    assert_eq!(d.decode(" [DONE] ").unwrap(), vec![Event::Done]);
    assert_eq!(
        d.decode(r#"{"error": {"message": "overloaded", "type": "server_error"}}"#)
            .unwrap(),
        vec![Event::Error(Failure::upstream("overloaded"))]
    );
    assert_eq!(
        d.decode(r#"{"error": "plain text"}"#).unwrap(),
        vec![Event::Error(Failure::upstream("plain text"))]
    );
    assert!(matches!(d.decode("not json"), Err(ParseError::NotJson(_))));
    assert!(matches!(d.decode("[1, 2]"), Err(ParseError::NotJson(_))));
}

#[test]
fn a_usage_chunk_may_also_carry_a_delta() {
    let mut d = ChunkDecoder::new();
    let both = json!({"id": "chatcmpl-1", "model": "qwen",
        "choices": [{"index": 0, "delta": {"content": "!"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 2}});
    assert_eq!(
        d.decode(&both.to_string()).unwrap(),
        vec![
            Event::Usage(Usage {
                input_tokens: 1,
                output_tokens: 2,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_reported: false,
                thinking_tokens: 0,
            }),
            start(),
            Event::TextDelta("!".into()),
            Event::Finish(StopReason::EndTurn),
        ],
        "the first chunk's usage comes ahead of the message it opens"
    );
}

// ---- completed responses ----

#[test]
fn completed_response_yields_the_stream_events() {
    let body = json!({
        "id": "chatcmpl-9", "object": "chat.completion", "model": "qwen",
        "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
            "role": "assistant",
            "reasoning_content": "plan",
            "content": "Reading",
            "tool_calls": [
                {"id": "call_a", "type": "function", "function": {"name": "read", "arguments": "{\"path\":\"a\"}"}},
                {"type": "function", "function": {"name": "bash", "arguments": "{}"}}
            ]
        }}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 7}
    });
    let events = decode_response(&serde_json::to_vec(&body).unwrap()).unwrap();
    assert_eq!(events.len(), 9, "{events:?}");
    assert_eq!(
        events[0],
        Event::Start {
            id: "chatcmpl-9".into(),
            model: "qwen".into()
        }
    );
    assert_eq!(events[1], Event::ThinkingDelta("plan".into()));
    assert_eq!(events[2], Event::TextDelta("Reading".into()));
    assert_eq!(
        events[3],
        Event::ToolCallStart {
            index: 0,
            id: "call_a".into(),
            name: "read".into()
        }
    );
    assert_eq!(
        events[4],
        Event::ToolCallDelta {
            index: 0,
            arguments: "{\"path\":\"a\"}".into()
        }
    );
    assert!(
        matches!(&events[5], Event::ToolCallStart { index: 1, id, name } if id.starts_with("call_") && name == "bash")
    );
    assert_eq!(
        events[6],
        Event::ToolCallDelta {
            index: 1,
            arguments: "{}".into()
        }
    );
    assert_eq!(events[7], Event::Finish(StopReason::ToolUse));
    assert_eq!(
        events[8],
        Event::Usage(Usage {
            input_tokens: 5,
            output_tokens: 7,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_reported: false,
            thinking_tokens: 0,
        })
    );
    assert_eq!(
        decode_response(br#"{"choices": []}"#),
        Err(ResponseError::NoChoices)
    );
    assert!(matches!(
        decode_response(b"[]"),
        Err(ResponseError::Parse(_))
    ));
}

// ---- error bodies ----

#[test]
fn error_message_prefers_the_documented_field() {
    let message = |raw: &[u8]| decode_error(None, raw).message;
    assert_eq!(
        message(
            br#"{"error": {"message": "bad key", "type": "invalid_request_error", "code": null}}"#
        ),
        "bad key"
    );
    assert_eq!(message(br#"{"error": "quota"}"#), "quota");
    assert_eq!(
        message(br#"{"detail": "Not Found"}"#),
        r#"{"detail": "Not Found"}"#
    );
    assert_eq!(message(b"  <html>gateway</html>\n"), "<html>gateway</html>");
    assert_eq!(message(b""), "");
    let long = "x".repeat(300);
    assert_eq!(message(long.as_bytes()).len(), 200);
    assert_eq!(message(b"\xff\xfe"), "\u{FFFD}\u{FFFD}");
}

#[test]
fn the_status_names_the_kind_and_the_body_fills_in_where_it_cannot() {
    // A status the API defines wins over whatever the body calls it.
    assert_eq!(
        decode_error(
            Some(429),
            br#"{"error": {"message": "slow", "type": "server_error"}}"#
        )
        .kind,
        FailureKind::RateLimit
    );
    // 500 and 503 say only "it failed", so the document's own name is taken.
    assert_eq!(
        decode_error(
            Some(503),
            br#"{"error": {"message": "busy", "type": "overloaded_error"}}"#
        )
        .kind,
        FailureKind::Overloaded
    );
    assert_eq!(
        decode_error(
            Some(500),
            br#"{"error": {"message": "no key", "code": "invalid_api_key"}}"#
        )
        .kind,
        FailureKind::Authentication
    );
    // Inside a stream there is no status at all.
    assert_eq!(
        decode_error(
            None,
            br#"{"error": {"message": "nope", "type": "server_error"}}"#
        )
        .kind,
        FailureKind::Upstream
    );
    assert_eq!(
        decode_error(Some(500), b"upstream died").kind,
        FailureKind::Upstream
    );
}

// ---- review hardening ----

#[test]
fn unnumbered_deltas_continue_the_latest_call() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    assert_eq!(
        d.decode(&chunk(json!({"tool_calls": [{"id": "call_1", "function": {"name": "read", "arguments": ""}}]}), None))
            .unwrap(),
        vec![Event::ToolCallStart {
            index: 0,
            id: "call_1".into(),
            name: "read".into()
        }]
    );
    assert_eq!(
        d.decode(&chunk(
            json!({"tool_calls": [{"function": {"arguments": "{\"path\":"}}]}),
            None
        ))
        .unwrap(),
        vec![Event::ToolCallDelta {
            index: 0,
            arguments: "{\"path\":".into()
        }]
    );
    assert_eq!(
        d.decode(&chunk(
            json!({"tool_calls": [{"function": {"arguments": "\"a\"}"}}]}),
            None
        ))
        .unwrap(),
        vec![Event::ToolCallDelta {
            index: 0,
            arguments: "\"a\"}".into()
        }]
    );
    let next = d
        .decode(&chunk(json!({"tool_calls": [{"id": "call_2", "function": {"name": "bash", "arguments": "{}"}}]}), None))
        .unwrap();
    assert!(
        matches!(next[0], Event::ToolCallStart { index: 1, .. }),
        "{next:?}"
    );
}

#[test]
fn a_call_that_never_gets_a_name_is_reported_at_the_end() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    d.decode(&chunk(
        json!({"tool_calls": [{"index": 3, "id": "call_x", "function": {"arguments": "{}"}}]}),
        None,
    ))
    .unwrap();
    let tail = d.finish();
    assert!(
        matches!(&tail[..], [Event::Error(f)] if f.message.contains("3") && f.message.contains("name")),
        "{tail:?}"
    );
    assert_eq!(ChunkDecoder::new().finish(), vec![]);
}

#[test]
fn vllm_style_error_objects_are_errors() {
    let mut d = ChunkDecoder::new();
    let vllm =
        r#"{"object":"error","message":"prompt too long","type":"BadRequestError","code":400}"#;
    let failure = Failure::new(FailureKind::InvalidRequest, "prompt too long");
    assert_eq!(d.decode(vllm).unwrap(), vec![Event::Error(failure.clone())]);
    assert_eq!(decode_error(None, vllm.as_bytes()), failure);
    assert!(matches!(
        decode_response(vllm.as_bytes()),
        Ok(events) if events == vec![Event::Error(failure)]
    ));
}

/// LM Studio's answer to a prompt over its context, as an HTTP 400 body.
const LM_STUDIO_OVERFLOW: &str = r#"{"error":"Engine protocol predict request returned 400: {\"error\":{\"code\":400,\"message\":\"request (60016 tokens) exceeds the available context size (8192 tokens), try increasing it\",\"type\":\"exceed_context_size_error\",\"n_prompt_tokens\":60016,\"n_ctx\":8192}}"}"#;

/// The same answer inside an event stream that began with HTTP 200.
const LM_STUDIO_STREAMED_OVERFLOW: &str = r#"{"error":{"message":"Engine protocol predict request returned 400: {\"error\":{\"code\":400,\"message\":\"request (60016 tokens) exceeds the available context size (8192 tokens), try increasing it\",\"type\":\"exceed_context_size_error\",\"n_prompt_tokens\":60016,\"n_ctx\":8192}}"},"message":"Engine protocol predict request returned 400: {\"error\":{\"code\":400,\"message\":\"request (60016 tokens) exceeds the available context size (8192 tokens), try increasing it\",\"type\":\"exceed_context_size_error\",\"n_prompt_tokens\":60016,\"n_ctx\":8192}}"}"#;

#[test]
fn a_context_overflow_is_recognised_by_its_name_or_its_words() {
    let overflows =
        |status: Option<u16>, raw: &str| decode_error(status, raw.as_bytes()).kind.overflow();
    for name in [
        "context_length_exceeded",
        "exceed_context_size_error",
        "Context_Length_Exceeded",
    ] {
        let as_type = json!({"error": {"message": "too big", "type": name}}).to_string();
        let as_code = json!({"error": {"message": "too big", "code": name}}).to_string();
        assert!(overflows(Some(400), &as_type).is_some(), "{name}");
        assert!(overflows(None, &as_code).is_some(), "{name}");
    }
    for message in [
        "This model's maximum context length is 8192 tokens. However, you requested 9000 tokens",
        "request (60016 tokens) exceeds the available context size (8192 tokens)",
        "The context size has been exceeded.",
        "Maximum Context Length is 4096",
        "litellm.ContextWindowExceededError: litellm.BadRequestError: HostedVLLMException - input too big",
        "litellm.ContextWindowExceededError: litellm._pre_call_checks: Context Window exceeded for given call. No models have context window large enough for this call.",
    ] {
        let document = json!({"error": {"message": message, "type": "BadRequestError"}});
        assert!(
            overflows(Some(400), &document.to_string()).is_some(),
            "{message}"
        );
    }
    // The body's words are more specific than whatever status carried them.
    let vllm = r#"{"object":"error","message":"This model's maximum context length is 8192 tokens.","type":"BadRequestError","code":400}"#;
    assert!(overflows(Some(500), vllm).is_some());
    assert_eq!(
        decode_error(Some(400), br#"{"error": {"message": "bad tool schema"}}"#).kind,
        FailureKind::InvalidRequest
    );
}

#[test]
fn a_refusal_of_images_is_recognised_whatever_status_it_came_with() {
    let vllm = r#"{"object":"error","message":"m is not a multimodal model","type":"BadRequestError","code":400}"#;
    let lm_studio = r#"{"error":"Model does not support images. Please use a model that does."}"#;
    for raw in [vllm, lm_studio] {
        for status in [Some(400), Some(404), Some(500), None] {
            assert_eq!(
                decode_error(status, raw.as_bytes()).kind,
                FailureKind::ImagesRefused,
                "{status:?} {raw}"
            );
        }
    }
}

#[test]
fn a_context_overflow_name_is_matched_whatever_its_case_and_separators() {
    let camel = r#"{"error":{"type":"ContextLengthExceeded","message":"x"}}"#;
    assert_eq!(
        decode_error(None, camel.as_bytes()).kind,
        FailureKind::ContextExceeded(Overflow::Unmeasured { limit: None })
    );
}

#[test]
fn each_servers_overflow_decodes_with_the_sizes_its_words_give() {
    let detail = serde_json::from_str::<Value>(LM_STUDIO_OVERFLOW).unwrap()["error"]
        .as_str()
        .unwrap()
        .to_owned();
    let lm_studio = Failure::new(
        FailureKind::ContextExceeded(Overflow::Prompt {
            tokens: 60016,
            limit: 8192,
        }),
        detail,
    );
    assert_eq!(
        decode_error(Some(400), LM_STUDIO_OVERFLOW.as_bytes()),
        lm_studio
    );
    assert_eq!(
        ChunkDecoder::new()
            .decode(LM_STUDIO_STREAMED_OVERFLOW)
            .unwrap(),
        vec![Event::Error(lm_studio)],
        "a streamed frame reads as the document does"
    );

    let vllm = r#"{"object":"error","message":"'max_tokens' or 'max_completion_tokens' is too large: 2000. This model's maximum context length is 8192 tokens and your request has 7000 input tokens (2000 > 8192 - 7000).","type":"BadRequestError","param":"max_tokens","code":400}"#;
    assert_eq!(
        decode_error(Some(400), vllm.as_bytes()).kind,
        FailureKind::ContextExceeded(Overflow::Output {
            prompt: 7000,
            requested: 2000,
            limit: 8192,
        })
    );
    let llama_server = r#"{"error":{"code":400,"message":"request (8192 tokens) exceeds the available context size (8192 tokens), try increasing it","type":"exceed_context_size_error","n_prompt_tokens":8192,"n_ctx":8192}}"#;
    assert_eq!(
        decode_error(Some(400), llama_server.as_bytes()).kind,
        FailureKind::ContextExceeded(Overflow::Prompt {
            tokens: 8192,
            limit: 8192,
        })
    );
    let unsized_words = r#"{"error":"The context size has been exceeded."}"#;
    assert_eq!(
        decode_error(Some(500), unsized_words.as_bytes()).kind,
        FailureKind::ContextExceeded(Overflow::Unmeasured { limit: None })
    );
}

#[test]
fn a_null_error_field_is_not_an_error() {
    let mut d = ChunkDecoder::new();
    let with_null = json!({"id": "chatcmpl-1", "model": "qwen", "error": null,
        "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": null}]});
    assert_eq!(
        d.decode(&with_null.to_string()).unwrap(),
        vec![start(), Event::TextDelta("ok".into())]
    );
    let body = json!({"id": "chatcmpl-9", "error": null,
        "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]});
    let events = decode_response(&serde_json::to_vec(&body).unwrap()).unwrap();
    assert!(
        events.contains(&Event::TextDelta("ok".into())),
        "{events:?}"
    );
}

#[test]
fn a_turn_whose_parts_were_all_dropped_still_keeps_role_alternation() {
    let r = request(vec![
        user(vec![Part::Text("go".into())]),
        assistant(vec![]),
        user(vec![Part::Text("continue".into())]),
        user(vec![Part::ToolResult {
            tool_use_id: "t".into(),
            content: "r".into(),
            images: vec![],
            is_error: false,
        }]),
    ]);
    assert_eq!(
        encoded(&r)["messages"],
        json!([
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": ""},
            {"role": "user", "content": "continue"},
            {"role": "tool", "tool_call_id": "t", "content": "r"}
        ])
    );
}

#[test]
fn mid_conversation_system_messages_stay_in_place() {
    let mut r = request(vec![
        user(vec![Part::Text("hi".into())]),
        RequestMessage {
            role: Role::System,
            parts: vec![Part::Text("env changed".into()), Part::Text("again".into())],
            reasoning: vec![],
        },
        assistant(vec![Part::Text("ok".into())]),
    ]);
    r.system = Some("top".into());
    assert_eq!(
        encoded(&r)["messages"],
        json!([
            {"role": "system", "content": "top"},
            {"role": "user", "content": "hi"},
            {"role": "system", "content": "env changed\n\nagain"},
            {"role": "assistant", "content": "ok"}
        ])
    );
}

fn with_mid_conversation_system() -> Request {
    let mut r = request(vec![
        user(vec![Part::Text("hi".into())]),
        RequestMessage {
            role: Role::System,
            parts: vec![Part::Text("env changed".into())],
            reasoning: vec![],
        },
        assistant(vec![Part::Text("ok".into())]),
    ]);
    r.system = Some("top".into());
    r
}

#[test]
fn merge_appends_mid_conversation_system_text_to_the_leading_system() {
    let body = placed(&with_mid_conversation_system(), SystemPlacement::Merge);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "top\n\nenv changed"},
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": "ok"}
        ])
    );
    let mut r = with_mid_conversation_system();
    r.system = None;
    let body = placed(&r, SystemPlacement::Merge);
    assert_eq!(
        body["messages"][0],
        json!({"role": "system", "content": "env changed"})
    );
}

#[test]
fn user_sends_a_mid_conversation_system_as_a_user_message() {
    let body = placed(&with_mid_conversation_system(), SystemPlacement::User);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "top"},
            {"role": "user", "content": "hi"},
            {"role": "user", "content": "<system-reminder>\nenv changed\n</system-reminder>"},
            {"role": "assistant", "content": "ok"}
        ])
    );
}

#[test]
fn a_leading_system_message_stays_system_under_user_placement() {
    let mut r = request(vec![
        RequestMessage {
            role: Role::System,
            parts: vec![Part::Text("top".into())],
            reasoning: vec![],
        },
        user(vec![Part::Text("hi".into())]),
    ]);
    r.system = None;
    let body = placed(&r, SystemPlacement::User);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "top"},
            {"role": "user", "content": "hi"}
        ])
    );
}

#[test]
fn merge_skips_an_empty_system_message() {
    let mut r = request(vec![
        user(vec![Part::Text("hi".into())]),
        RequestMessage {
            role: Role::System,
            parts: vec![],
            reasoning: vec![],
        },
    ]);
    r.system = Some("top".into());
    let body = placed(&r, SystemPlacement::Merge);
    assert_eq!(
        body["messages"][0],
        json!({"role": "system", "content": "top"})
    );
}

#[test]
fn a_failed_tool_result_is_marked_for_the_model() {
    let r = request(vec![user(vec![Part::ToolResult {
        tool_use_id: "t".into(),
        content: "permission denied".into(),
        images: vec![],
        is_error: true,
    }])]);
    assert_eq!(
        encoded(&r)["messages"][0],
        json!({"role": "tool", "tool_call_id": "t", "content": "[tool error]\npermission denied"})
    );
}

#[test]
fn usage_with_only_a_total_still_reports_input_tokens() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    let usage = json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
        "usage": {"total_tokens": 46, "completion_tokens": 34}});
    let events = d.decode(&usage.to_string()).unwrap();
    assert!(
        matches!(events.first(), Some(Event::Usage(u)) if u.input_tokens == 12 && u.output_tokens == 34),
        "{events:?}"
    );
}

#[test]
fn images_in_a_tool_result_follow_it_in_a_user_message() {
    let image = Image {
        media_type: "image/png".into(),
        data: "AAAA".into(),
    };
    let r = request(vec![user(vec![
        Part::ToolResult {
            tool_use_id: "toolu_1".into(),
            content: String::new(),
            images: vec![image.clone()],
            is_error: false,
        },
        Part::ToolResult {
            tool_use_id: "toolu_2".into(),
            content: "text too".into(),
            images: vec![image.clone(), image],
            is_error: false,
        },
        Part::Text("what do you see".into()),
    ])]);
    let png = json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}});
    assert_eq!(
        encoded(&r)["messages"],
        json!([
            {"role": "tool", "tool_call_id": "toolu_1", "content": "(1 image from this tool call follows in the next user message)"},
            {"role": "tool", "tool_call_id": "toolu_2", "content": "text too\n\n(2 images from this tool call follow in the next user message)"},
            {"role": "user", "content": [
                {"type": "text", "text": "Image from tool call toolu_1:"}, png,
                {"type": "text", "text": "Images from tool call toolu_2:"}, png, png,
                {"type": "text", "text": "what do you see"}
            ]}
        ])
    );
}

#[test]
fn cached_prompt_tokens_are_split_out_of_the_input_count() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    let usage_only = json!({"id": "chatcmpl-1", "model": "qwen", "choices": [],
        "usage": {"prompt_tokens": 25000, "completion_tokens": 40, "total_tokens": 25040,
                  "prompt_tokens_details": {"cached_tokens": 24000}}});
    assert_eq!(
        d.decode(&usage_only.to_string()).unwrap(),
        vec![Event::Usage(Usage {
            input_tokens: 1000,
            output_tokens: 40,
            cache_read_tokens: 24000,
            cache_creation_tokens: 0,
            cache_reported: true,
            thinking_tokens: 0,
        })]
    );
    let inconsistent = json!({"id": "x", "choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 1,
        "prompt_tokens_details": {"cached_tokens": 50}}});
    assert_eq!(
        d.decode(&inconsistent.to_string()).unwrap(),
        vec![Event::Usage(Usage {
            input_tokens: 0,
            output_tokens: 1,
            cache_read_tokens: 50,
            cache_creation_tokens: 0,
            cache_reported: true,
            thinking_tokens: 0,
        })],
        "a cache count above the prompt count cannot go negative"
    );
    let body = json!({"id": "chatcmpl-9", "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 100, "completion_tokens": 5, "prompt_tokens_details": {"cached_tokens": 60}}});
    let events = decode_response(&serde_json::to_vec(&body).unwrap()).unwrap();
    assert!(
        events.contains(&Event::Usage(Usage {
            input_tokens: 40,
            output_tokens: 5,
            cache_read_tokens: 60,
            cache_creation_tokens: 0,
            cache_reported: true,
            thinking_tokens: 0,
        })),
        "{events:?}"
    );
}

#[test]
fn reasoning_tokens_and_refusals_are_carried() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    let usage = json!({"id": "x", "choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 30,
        "completion_tokens_details": {"reasoning_tokens": 25}}});
    assert_eq!(
        d.decode(&usage.to_string()).unwrap(),
        vec![Event::Usage(Usage {
            input_tokens: 10,
            output_tokens: 30,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_reported: false,
            thinking_tokens: 25,
        })]
    );
    assert_eq!(
        d.decode(&chunk(
            json!({"refusal": "I cannot help with that."}),
            Some("content_filter")
        ))
        .unwrap(),
        vec![
            Event::TextDelta("I cannot help with that.".into()),
            Event::Finish(StopReason::Refusal),
        ]
    );
}

#[test]
fn user_effort_and_parallel_tool_calls_are_forwarded() {
    let mut r = request(vec![user(vec![Part::Text("hi".into())])]);
    r.user = Some("device-1".into());
    r.reasoning_effort = Some("high".into());
    r.disable_parallel_tool_calls = true;
    let body = encoded(&r);
    assert_eq!(body["user"], json!("device-1"));
    assert_eq!(body["reasoning_effort"], json!("high"));
    assert_eq!(body["parallel_tool_calls"], json!(false));
    let plain = encoded(&request(vec![user(vec![Part::Text("hi".into())])]));
    for key in ["user", "reasoning_effort", "parallel_tool_calls"] {
        assert!(plain.get(key).is_none(), "{key} absent when unset");
    }
}

#[test]
fn object_schemas_without_properties_get_an_empty_map() {
    let mut r = request(vec![user(vec![Part::Text("hi".into())])]);
    r.tools = vec![
        Tool {
            name: "noop".into(),
            description: None,
            parameters: json!({"type": "object"}),
        },
        Tool {
            name: "kept".into(),
            description: None,
            parameters: json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]}),
        },
        Tool {
            name: "odd".into(),
            description: None,
            parameters: json!({"type": "string"}),
        },
    ];
    let tools = encoded(&r)["tools"].clone();
    assert_eq!(
        tools[0]["function"]["parameters"],
        json!({"type": "object", "properties": {}})
    );
    assert_eq!(
        tools[1]["function"]["parameters"],
        json!({"type": "object", "properties": {"a": {"type": "string"}}, "required": ["a"]})
    );
    assert_eq!(
        tools[2]["function"]["parameters"],
        json!({"type": "string"})
    );
}

#[test]
fn the_cached_prompt_count_is_read_wherever_a_backend_puts_it() {
    // Every one of these reports a prompt of 25,000 tokens of which 24,000
    // were read from a cache, and every one of them counts the cached tokens
    // inside `prompt_tokens`; only the name and the place differ.
    let cases = [
        // OpenAI, Azure, vLLM, SGLang, Groq, OpenRouter, llama.cpp, Ollama.
        json!({"prompt_tokens": 25000, "completion_tokens": 40,
               "prompt_tokens_details": {"cached_tokens": 24000}}),
        // DeepSeek names its own pair at the top level.
        json!({"prompt_tokens": 25000, "completion_tokens": 40,
               "prompt_cache_hit_tokens": 24000, "prompt_cache_miss_tokens": 1000}),
        // Together reports it flat on some models.
        json!({"prompt_tokens": 25000, "completion_tokens": 40, "cached_tokens": 24000}),
        // LiteLLM proxying Anthropic keeps Anthropic's names at the top level
        // while recomputing `prompt_tokens` to the OpenAI meaning.
        json!({"prompt_tokens": 25000, "completion_tokens": 40,
               "cache_read_input_tokens": 24000}),
    ];
    for usage in cases {
        let body = json!({"id": "x", "choices": [], "usage": usage});
        let mut d = ChunkDecoder::new();
        d.decode(&chunk(json!({"role": "assistant"}), None))
            .unwrap();
        assert_eq!(
            d.decode(&body.to_string()).unwrap(),
            vec![Event::Usage(Usage {
                input_tokens: 1000,
                output_tokens: 40,
                cache_read_tokens: 24000,
                cache_creation_tokens: 0,
                cache_reported: true,
                thinking_tokens: 0,
            })],
            "{body}"
        );
    }
}

#[test]
fn a_cache_write_is_kept_out_of_the_input_count() {
    // A prompt of 25,500: 24,000 read from cache, 500 written to it, 1,000
    // neither. Each backend names the write differently, and each counts it
    // inside `prompt_tokens`.
    let cases = [
        // OpenAI, Azure, OpenRouter.
        json!({"prompt_tokens": 25500, "completion_tokens": 40,
               "prompt_tokens_details": {"cached_tokens": 24000, "cache_write_tokens": 500}}),
        // vLLM's local prefix-cache write.
        json!({"prompt_tokens": 25500, "completion_tokens": 40,
               "prompt_tokens_details": {"cached_tokens": 24000, "created_cache_tokens": 500}}),
        // LiteLLM, in the details object and again at the top level.
        json!({"prompt_tokens": 25500, "completion_tokens": 40,
               "prompt_tokens_details": {"cached_tokens": 24000, "cache_creation_tokens": 500},
               "cache_read_input_tokens": 24000, "cache_creation_input_tokens": 500}),
    ];
    for usage in cases {
        let body = json!({"id": "x", "usage": usage,
            "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]});
        let events = decode_response(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert!(
            events.contains(&Event::Usage(Usage {
                input_tokens: 1000,
                output_tokens: 40,
                cache_read_tokens: 24000,
                cache_creation_tokens: 500,
                cache_reported: true,
                thinking_tokens: 0,
            })),
            "{body}: {events:?}"
        );
    }
}

#[test]
fn a_backend_that_says_nothing_about_caching_is_not_one_that_cached_nothing() {
    // vLLM ships with prefix caching on and --enable-prompt-tokens-details
    // off, and SGLang with --enable-cache-report off; both then omit the
    // details object entirely. Reading that as a cache that never hit is how
    // an operator is told their cache is broken when their flag is.
    let quiet = [
        json!({"prompt_tokens": 25000, "completion_tokens": 40}),
        json!({"prompt_tokens": 25000, "completion_tokens": 40, "prompt_tokens_details": null}),
    ];
    for usage in quiet {
        let body = json!({"id": "x", "usage": usage,
            "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]});
        let events = decode_response(&serde_json::to_vec(&body).unwrap()).unwrap();
        assert!(
            events.contains(&Event::Usage(Usage {
                input_tokens: 25000,
                output_tokens: 40,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cache_reported: false,
                thinking_tokens: 0,
            })),
            "{body}: {events:?}"
        );
    }
    // A backend that answered the question with a zero did report.
    let told = json!({"id": "x",
        "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 25000, "completion_tokens": 40,
                  "prompt_tokens_details": {"cached_tokens": 0}}});
    let events = decode_response(&serde_json::to_vec(&told).unwrap()).unwrap();
    assert!(
        events.contains(&Event::Usage(Usage {
            input_tokens: 25000,
            output_tokens: 40,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            cache_reported: true,
            thinking_tokens: 0,
        })),
        "{events:?}"
    );
}

#[test]
fn model_lists_give_up_their_context_window_whatever_the_server_calls_it() {
    let rows = decode_models(
        br#"{"data": [
            {"id": "vllm", "max_model_len": 32768},
            {"id": "lmstudio", "max_context_length": 131072, "loaded_context_length": 8192},
            {"id": "openrouter", "context_length": 200000},
            {"id": "bedrock", "max_input_tokens": 12000},
            {"id": "plain"},
            {"id": "odd", "max_model_len": "big"}
        ]}"#,
    );
    let windows: Vec<(&str, Option<u64>)> = rows
        .iter()
        .map(|m| (m.id.as_str(), m.context_window))
        .collect();
    assert_eq!(
        windows,
        [
            ("vllm", Some(32768)),
            ("lmstudio", Some(8192)),
            ("openrouter", Some(200000)),
            ("bedrock", Some(12000)),
            ("plain", None),
            ("odd", None),
        ]
    );
}

#[test]
fn a_tool_call_waiting_for_its_name_cannot_grow_without_bound() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    let piece = "x".repeat(64 * 1024);
    let mut reported = None;
    for _ in 0..(MAX_PENDING_ARGUMENTS / piece.len()) + 2 {
        let events = d
            .decode(&chunk(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": piece}}]}),
                None,
            ))
            .unwrap();
        if let Some(Event::Error(failure)) = events.first() {
            reported = Some(failure.message.clone());
            break;
        }
    }
    let reported = reported.expect("a call that never names itself is cut off");
    assert!(reported.contains("tool call"), "{reported}");
    // Nothing is held for it afterwards.
    d.decode(&chunk(json!({}), Some("tool_calls"))).unwrap();
    assert_eq!(d.finish(), vec![]);
}

#[test]
fn a_stream_cannot_open_unboundedly_many_tool_calls() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    let mut reported = None;
    for index in 0..MAX_CALLS + 2 {
        let events = d
            .decode(&chunk(
                json!({"tool_calls": [{"index": index, "id": format!("call_{index}"), "function": {"name": "read", "arguments": "{}"}}]}),
                None,
            ))
            .unwrap();
        if let Some(Event::Error(failure)) = events.first() {
            reported = Some((index, failure.message.clone()));
            break;
        }
    }
    let (index, message) = reported.expect("a stream of tool calls is cut off");
    assert_eq!(index, MAX_CALLS, "{message}");
    assert!(message.contains("tool call"), "{message}");
}

#[test]
fn an_unnumbered_call_after_the_last_index_ends_the_stream_instead_of_wrapping() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    d.decode(&chunk(
        json!({"tool_calls": [{"index": u32::MAX, "id": "a", "function": {"name": "f", "arguments": "{}"}}]}),
        None,
    ))
    .unwrap();
    let events = d
        .decode(&chunk(
            json!({"tool_calls": [{"id": "b", "function": {"name": "g", "arguments": "{}"}}]}),
            None,
        ))
        .unwrap();
    assert!(
        matches!(events.first(), Some(Event::Error(_))),
        "{events:?}"
    );
}

#[test]
fn usage_counts_at_the_edge_do_not_overflow() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    let usage = json!({"id": "c", "object": "chat.completion.chunk", "model": "m", "choices": [],
        "usage": {"prompt_tokens": 5, "completion_tokens": 1,
                  "cache_read_input_tokens": u64::MAX, "prompt_tokens_details": {"cache_write_tokens": 1}}});
    let events = d.decode(&usage.to_string()).unwrap();
    assert!(
        matches!(events.first(), Some(Event::Usage(u)) if u.input_tokens == 0),
        "{events:?}"
    );
}

#[test]
fn an_index_too_large_for_the_ir_starts_its_own_call() {
    let mut d = ChunkDecoder::new();
    d.decode(&chunk(json!({"role": "assistant"}), None))
        .unwrap();
    d.decode(&chunk(json!({"tool_calls": [{"index": 0, "id": "call_a", "function": {"name": "read", "arguments": "{}"}}]}), None))
        .unwrap();
    // Truncated to `u32` this index is 0, which would fold the call into the
    // one already started and lose its name.
    let events = d
        .decode(&chunk(json!({"tool_calls": [{"index": 4_294_967_296u64, "id": "call_b", "function": {"name": "bash", "arguments": "{}"}}]}), None))
        .unwrap();
    assert!(
        matches!(&events[0], Event::ToolCallStart { index: 1, name, .. } if name == "bash"),
        "{events:?}"
    );
}

#[test]
fn the_output_token_limit_is_written_under_the_name_chosen() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.temperature = Some(0.5);
    let options = EncodeOptions {
        max_tokens_field: MaxTokensField::MaxCompletionTokens,
        ..Default::default()
    };
    assert_eq!(
        Value::Object(encode_request(&request, &options)).to_string(),
        r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"max_completion_tokens":100,"temperature":0.5,"stream":false}"#
    );
    request.max_tokens = None;
    let body = Value::Object(encode_request(&request, &options));
    assert_eq!(body.get("max_completion_tokens"), None);
    assert_eq!(body.get("max_tokens"), None);
}

#[test]
fn a_default_tool_choice_applies_to_a_request_with_tools_that_names_none() {
    let tool = Tool {
        name: "read".into(),
        description: None,
        parameters: json!({"type": "object", "properties": {}}),
    };
    let encoded = |tools: Vec<Tool>, choice: Option<ToolChoice>, default| {
        let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
        request.tools = tools;
        request.tool_choice = choice;
        let options = EncodeOptions {
            default_tool_choice: Some(default),
            ..Default::default()
        };
        Value::Object(encode_request(&request, &options))
    };
    assert_eq!(
        encoded(vec![tool.clone()], None, ToolChoiceDefault::Auto).to_string(),
        r#"{"model":"m","messages":[{"role":"user","content":"hi"}],"tools":[{"type":"function","function":{"name":"read","parameters":{"type":"object","properties":{}}}}],"tool_choice":"auto","max_tokens":100,"stream":false}"#
    );
    assert_eq!(
        encoded(vec![tool.clone()], None, ToolChoiceDefault::Required)["tool_choice"],
        "required"
    );
    assert_eq!(
        encoded(vec![tool.clone()], None, ToolChoiceDefault::None)["tool_choice"],
        "none"
    );
    assert_eq!(
        encoded(vec![], None, ToolChoiceDefault::Auto).get("tool_choice"),
        None,
        "a request without tools gets no default"
    );
    assert_eq!(
        encoded(
            vec![tool],
            Some(ToolChoice::Required),
            ToolChoiceDefault::Auto
        )["tool_choice"],
        "required",
        "what the client named is written"
    );
    assert_eq!(
        encoded(vec![], Some(ToolChoice::None), ToolChoiceDefault::Auto)["tool_choice"],
        "none",
        "with or without tools"
    );
}

#[test]
fn a_turn_that_only_calls_tools_gets_the_content_chosen() {
    let request = request(vec![
        assistant(vec![Part::ToolUse {
            id: "c1".into(),
            name: "read".into(),
            input: json!({}),
        }]),
        assistant(vec![
            Part::Text("Reading".into()),
            Part::ToolUse {
                id: "c2".into(),
                name: "read".into(),
                input: json!({}),
            },
        ]),
        assistant(vec![]),
    ]);
    let messages = |tool_only_content| {
        let options = EncodeOptions {
            tool_only_content,
            ..Default::default()
        };
        let body = Value::Object(encode_request(&request, &options));
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
    };
    let call = |id: &str| {
        format!(
            r#""tool_calls":[{{"id":"{id}","type":"function","function":{{"name":"read","arguments":"{{}}"}}}}]"#
        )
    };
    let with_text = format!(
        r#"{{"role":"assistant","content":"Reading",{}}}"#,
        call("c2")
    );
    let no_parts = r#"{"role":"assistant","content":""}"#.to_owned();
    assert_eq!(
        messages(ToolOnlyContent::Omitted),
        [
            format!(r#"{{"role":"assistant",{}}}"#, call("c1")),
            with_text.clone(),
            no_parts.clone()
        ]
    );
    assert_eq!(
        messages(ToolOnlyContent::Empty),
        [
            format!(r#"{{"role":"assistant","content":"",{}}}"#, call("c1")),
            with_text.clone(),
            no_parts.clone()
        ]
    );
    assert_eq!(
        messages(ToolOnlyContent::Null),
        [
            format!(r#"{{"role":"assistant","content":null,{}}}"#, call("c1")),
            with_text,
            no_parts
        ],
        "only a turn with tool calls and no text is touched"
    );
}

#[test]
fn strict_is_written_on_every_tool_definition_when_chosen() {
    let mut request = request(vec![user(vec![Part::Text("hi".into())])]);
    request.tools = vec![
        Tool {
            name: "read".into(),
            description: Some("Read".into()),
            parameters: json!({"type": "object", "properties": {}}),
        },
        Tool {
            name: "bare".into(),
            description: None,
            parameters: json!({"type": "object", "properties": {}}),
        },
    ];
    let tools = |tool_strict| {
        let options = EncodeOptions {
            tool_strict,
            ..Default::default()
        };
        Value::Object(encode_request(&request, &options))["tools"].to_string()
    };
    assert_eq!(
        tools(Some(false)),
        concat!(
            r#"[{"type":"function","function":{"name":"read","description":"Read","parameters":{"type":"object","properties":{}},"strict":false}},"#,
            r#"{"type":"function","function":{"name":"bare","parameters":{"type":"object","properties":{}},"strict":false}}]"#
        )
    );
    assert!(tools(Some(true)).ends_with(r#""strict":true}}]"#));
    assert!(!tools(None).contains("strict"));
}

#[test]
fn a_turns_reasoning_is_written_under_the_field_chosen() {
    let reasoned = |parts: Vec<Part>, reasoning: &[&str]| RequestMessage {
        role: Role::Assistant,
        parts,
        reasoning: reasoning.iter().map(|text| (*text).to_owned()).collect(),
    };
    let call = Part::ToolUse {
        id: "c1".into(),
        name: "read".into(),
        input: json!({}),
    };
    let request = request(vec![
        reasoned(
            vec![Part::Text("Reading".into()), call.clone()],
            &["First, ", "the file."],
        ),
        reasoned(vec![call], &["plan"]),
        reasoned(vec![Part::Text("Done".into())], &[]),
        reasoned(vec![Part::Text("Done".into())], &["", ""]),
        reasoned(vec![], &["only thought"]),
        RequestMessage {
            role: Role::User,
            parts: vec![Part::Text("hi".into())],
            reasoning: vec!["not a turn of the model".into()],
        },
    ]);
    let messages = |field: Option<&str>| {
        let options = EncodeOptions {
            reasoning_field: field.map(str::to_owned),
            ..Default::default()
        };
        let body = Value::Object(encode_request(&request, &options));
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
    };
    let calls = r#""tool_calls":[{"id":"c1","type":"function","function":{"name":"read","arguments":"{}"}}]"#;
    assert_eq!(
        messages(Some("reasoning_content")),
        [
            format!(
                r#"{{"role":"assistant","content":"Reading","reasoning_content":"First, the file.",{calls}}}"#
            ),
            format!(r#"{{"role":"assistant","reasoning_content":"plan",{calls}}}"#),
            r#"{"role":"assistant","content":"Done"}"#.to_owned(),
            r#"{"role":"assistant","content":"Done"}"#.to_owned(),
            r#"{"role":"assistant","content":"","reasoning_content":"only thought"}"#.to_owned(),
            r#"{"role":"user","content":"hi"}"#.to_owned(),
        ]
    );
    assert_eq!(
        messages(Some("reasoning"))[1],
        format!(r#"{{"role":"assistant","reasoning":"plan",{calls}}}"#)
    );
    assert!(
        messages(None)
            .iter()
            .all(|message| !message.contains("plan")),
        "no field, no reasoning"
    );
}
