use super::*;
use crate::anthropic::summary::{HINTS, NOTICES, WAKING};
use crate::body_field::BodyField;
use crate::ir::{Failure, FailureKind, Overflow};
use http::StatusCode;
use serde_json::{Value, json};

/// `rewrite` for a body already known to parse.
fn unwrapped_rewrite(body: &[u8], model: Option<&str>, drop_fields: &[String]) -> Option<Vec<u8>> {
    rewrite(body, model, drop_fields, &[], &[], false).expect("a body peek accepted")
}

#[test]
fn error_response_serializes_to_anthropic_shape() {
    let e = ErrorResponse::new(ErrorType::NotFoundError, "no such model").with_request_id("req_1");
    let json = serde_json::to_value(&e).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "type": "error",
            "error": {"type": "not_found_error", "message": "no such model"},
            "request_id": "req_1"
        })
    );
    assert_eq!(e.status(), StatusCode::NOT_FOUND);
    assert_eq!(ErrorType::OverloadedError.status().as_u16(), 529);
    assert_eq!(
        ErrorType::AuthenticationError.status(),
        StatusCode::UNAUTHORIZED
    );
}

/// The message `encode_error` writes for an overflow with `words`.
fn overflow_message(overflow: Overflow, words: &str) -> String {
    let failure = Failure::new(FailureKind::ContextExceeded(overflow), words);
    let document = encode_error(&failure);
    assert_eq!(document.error.kind, ErrorType::InvalidRequestError);
    document.error.message
}

#[test]
fn an_overflow_over_the_prompt_is_worded_with_both_sizes_then_the_backends_words() {
    assert_eq!(
        overflow_message(
            Overflow::Prompt {
                tokens: 60016,
                limit: 8192
            },
            "request (60016 tokens) exceeds the available context size (8192 tokens)"
        ),
        "prompt is too long: 60016 tokens > 8192 maximum (request (60016 tokens) exceeds the available context size (8192 tokens))"
    );
}

#[test]
fn an_overflow_over_the_output_is_worded_as_a_max_tokens_overflow() {
    assert_eq!(
        overflow_message(
            Overflow::Output {
                prompt: 30000,
                requested: 4000,
                limit: 32768
            },
            "(30000 in the messages, 4000 in the completion)"
        ),
        "input length and `max_tokens` exceed context limit: 30000 + 4000 > 32768 ((30000 in the messages, 4000 in the completion))"
    );
}

#[test]
fn an_overflow_without_sizes_keeps_the_prompt_is_too_long_start() {
    for limit in [None, Some(8192)] {
        assert_eq!(
            overflow_message(
                Overflow::Unmeasured { limit },
                "The context size has been exceeded."
            ),
            "prompt is too long: The context size has been exceeded."
        );
    }
}

#[test]
fn the_sized_wording_reads_back_with_claude_codes_patterns() {
    // Claude Code 2.1.332's pattern for the numbers after `prompt is too long`.
    // 2.1.341 narrows `[^0-9]` to `[^0-9p]` and adds a lookahead branch for a
    // repeated phrase that regex-lite cannot express; no `p` stands between the
    // phrase and the first number here, so both read what this one reads.
    let prompt_332 =
        regex_lite::Regex::new(r"(?i)prompt is too long[^0-9]*(\d+)\s*tokens?\s*>\s*(\d+)")
            .unwrap();
    let prompt_341 =
        regex_lite::Regex::new(r"prompt is too long[^0-9p]*(\d+)\s*tokens?\s*>\s*(\d+)").unwrap();
    let output = regex_lite::Regex::new(
        r"input length and `max_tokens` exceed context limit: (\d+) \+ (\d+) > (\d+)",
    )
    .unwrap();
    let numbers = |regex: &regex_lite::Regex, message: &str| -> Vec<String> {
        let captures = regex.captures(message).expect(message);
        captures
            .iter()
            .skip(1)
            .map(|group| group.unwrap().as_str().to_owned())
            .collect()
    };

    let words = "This model's maximum context length is 32768 tokens. However, you requested 40961 tokens (40000 in the messages, 961 in the completion).";
    let prompt = overflow_message(
        Overflow::Prompt {
            tokens: 40000,
            limit: 32768,
        },
        words,
    );
    assert_eq!(numbers(&prompt_332, &prompt), ["40000", "32768"]);
    assert_eq!(numbers(&prompt_341, &prompt), ["40000", "32768"]);

    let words = "'max_tokens' or 'max_completion_tokens' is too large: 2000. This model's maximum context length is 8192 tokens and your request has 7000 input tokens (2000 > 8192 - 7000).";
    let max_tokens = overflow_message(
        Overflow::Output {
            prompt: 7000,
            requested: 2000,
            limit: 8192,
        },
        words,
    );
    assert_eq!(numbers(&output, &max_tokens), ["7000", "2000", "8192"]);
    assert!(
        !prompt_332.is_match(&max_tokens),
        "an output overflow is not read as a prompt overflow: {max_tokens}"
    );
}

/// vLLM's Messages endpoint refusing a prompt over the context window, as an
/// HTTP 400 body.
const VLLM_OVERFLOW: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"This model's maximum context length is 8192 tokens. However, your prompt contains 9000 input tokens, which exceeds this limit even without any output tokens. Please reduce the length of the input prompt."}}"#;

#[test]
fn reword_error_changes_only_the_message_and_words_it_with_the_sizes() {
    let prompt = Overflow::Prompt {
        tokens: 9000,
        limit: 8192,
    };
    let reworded = reword_error(VLLM_OVERFLOW.as_bytes(), prompt).expect("reworded");
    let mut expected: Value = serde_json::from_str(VLLM_OVERFLOW).unwrap();
    let message = expected["error"]["message"].as_str().unwrap().to_owned();
    expected["error"]["message"] = Value::String(format!(
        "prompt is too long: 9000 tokens > 8192 maximum ({message})"
    ));
    assert_eq!(
        std::str::from_utf8(&reworded).unwrap(),
        serde_json::to_string(&expected).unwrap()
    );

    let with_more = r#"{"type":"error","error":{"param":"messages","type":"BadRequestError","message":"too big"},"request_id":"req_up"}"#;
    let output = Overflow::Output {
        prompt: 7000,
        requested: 2000,
        limit: 8192,
    };
    let reworded = reword_error(with_more.as_bytes(), output).unwrap();
    assert_eq!(
        std::str::from_utf8(&reworded).unwrap(),
        r#"{"type":"error","error":{"param":"messages","type":"BadRequestError","message":"input length and `max_tokens` exceed context limit: 7000 + 2000 > 8192 (too big)"},"request_id":"req_up"}"#,
        "unknown fields and the order of all of them are kept"
    );
}

#[test]
fn litellms_overflow_is_reworded_as_prompt_is_too_long() {
    let litellm = r#"{"type":"error","error":{"type":"invalid_request_error","message":"litellm.ContextWindowExceededError: litellm.BadRequestError: HostedVLLMException - input too big"}}"#;
    let message = reword_error(litellm.as_bytes(), Overflow::Unmeasured { limit: None })
        .map(|raw| serde_json::from_slice::<Value>(&raw).unwrap()["error"]["message"].clone());
    assert_eq!(
        message,
        Some(json!(
            "prompt is too long: litellm.ContextWindowExceededError: litellm.BadRequestError: HostedVLLMException - input too big"
        ))
    );
}

#[test]
fn a_reworded_overflow_is_not_reworded_again() {
    let prompt = Overflow::Prompt {
        tokens: 9000,
        limit: 8192,
    };
    for raw in [
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 9000 tokens > 8192 maximum (This model's maximum context length is 8192 tokens.)"}}"#,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: This model's maximum context length is 8192 tokens."}}"#,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"input length and `max_tokens` exceed context limit: 7000 + 2000 > 8192 (This model's maximum context length is 8192 tokens.)"}}"#,
    ] {
        assert_eq!(
            reword_error(raw.as_bytes(), prompt),
            Some(std::borrow::Cow::Borrowed(raw.as_bytes())),
            "{raw}"
        );
    }
}

#[test]
fn a_body_that_is_not_an_error_document_is_not_reworded() {
    for raw in [
        r#"{"type":"message","error":{"type":"invalid_request_error","message":"maximum context length is 8192"}}"#,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":8192}}"#,
        r#"{"object":"error","message":"This model's maximum context length is 8192 tokens.","type":"BadRequestError"}"#,
        "maximum context length is 8192",
    ] {
        assert_eq!(
            reword_error(raw.as_bytes(), Overflow::Unmeasured { limit: Some(8192) }),
            None,
            "{raw}"
        );
    }
}

#[test]
fn a_failure_the_client_acts_on_is_answered_400_whatever_status_it_came_with() {
    for kind in [
        FailureKind::ContextExceeded(Overflow::Unmeasured { limit: None }),
        FailureKind::ImagesRefused,
    ] {
        for status in [200, 400, 413, 422, 500, 503] {
            let upstream = StatusCode::from_u16(status).unwrap();
            assert_eq!(
                answer_status(&Failure::new(kind, "no"), upstream),
                StatusCode::BAD_REQUEST,
                "{kind:?} on {status}"
            );
        }
    }
    for (kind, status) in [
        (FailureKind::Authentication, 401),
        (FailureKind::RateLimit, 429),
        (FailureKind::Authentication, 500),
        (FailureKind::Upstream, 503),
    ] {
        let upstream = StatusCode::from_u16(status).unwrap();
        assert_eq!(
            answer_status(&Failure::new(kind, "no"), upstream),
            upstream,
            "{kind:?} keeps {status}"
        );
    }
}

#[test]
fn a_refusal_of_images_is_decoded_from_its_wording() {
    let vllm = r#"{"type":"error","error":{"type":"invalid_request_error","message":"m is not a multimodal model"}}"#;
    for status in [Some(400), Some(500), None] {
        let failure = decode_error(status, vllm.as_bytes());
        assert_eq!(failure.kind, FailureKind::ImagesRefused);
        assert_eq!(failure.message, "m is not a multimodal model");
    }
}

#[test]
fn a_context_overflow_is_decoded_from_its_wording_and_not_from_the_apis_own() {
    assert_eq!(
        decode_error(Some(400), VLLM_OVERFLOW.as_bytes()).kind,
        FailureKind::ContextExceeded(Overflow::Prompt {
            tokens: 9000,
            limit: 8192
        })
    );
    let named = r#"{"type":"error","error":{"type":"ContextLengthExceeded","message":"x"}}"#;
    assert_eq!(
        decode_error(None, named.as_bytes()).kind,
        FailureKind::ContextExceeded(Overflow::Unmeasured { limit: None })
    );
    let anthropic = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#;
    assert_eq!(
        decode_error(Some(400), anthropic.as_bytes()).kind,
        FailureKind::InvalidRequest
    );
}

#[test]
fn decode_models_reads_anthropic_shape_only() {
    let anthropic = br#"{"data":[{"id":"claude-opus-4-5","type":"model","display_name":"Opus","created_at":"2025-01-01T00:00:00Z"}]}"#;
    let opus = decode_models(anthropic);
    assert_eq!(opus.len(), 1);
    assert_eq!(opus[0].id, "claude-opus-4-5");
    assert_eq!(opus[0].display_name, "Opus");
    assert!(opus[0].context_window.is_none());

    let openai = br#"{"object":"list","data":[{"id":"grok-4","object":"model","created":1700000000,"owned_by":"xai"}]}"#;
    assert!(
        decode_models(openai).is_empty(),
        "OpenAI lists belong to the OpenAI codec"
    );
    assert!(decode_models(b"not json").is_empty());
}

#[test]
fn encode_model_writes_claude_code_catalog_fields() {
    let model = crate::ir::Model {
        id: "grok-4.6".into(),
        display_name: "Grok 4.6".into(),
        created_at: None,
        context_window: Some(500_000),
        max_output_tokens: None,
        effort: Some(crate::ir::Effort {
            levels: vec!["low".into(), "high".into()],
            default: Some("high".into()),
        }),
    };
    let row = encode_model(&model);
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(json["type"], "model");
    assert_eq!(json["name"], "Grok 4.6");
    assert_eq!(json["context_window"], 500000);
    assert_eq!(json["runtime"]["max_input_tokens"], 500000);
    assert_eq!(json["runtime"]["default_effort"], "high");
    assert_eq!(json["thinking"]["effort_options"][0]["id"], "low");
}

#[test]
fn model_list_fills_first_and_last() {
    let row = |id: &str, display_name: &str| {
        encode_model(&crate::ir::Model {
            id: id.into(),
            display_name: display_name.into(),
            created_at: None,
            context_window: None,
            max_output_tokens: None,
            effort: None,
        })
    };
    let list = ModelList::all(vec![row("a", "A"), row("b", "B")]);
    assert_eq!(list.first_id.as_deref(), Some("a"));
    assert_eq!(list.last_id.as_deref(), Some("b"));
    assert!(!list.has_more);
    let json = serde_json::to_value(&list).unwrap();
    assert_eq!(json["data"][0]["type"], "model");
    assert_eq!(json["data"][1]["display_name"], "B");

    let empty = ModelList::all(vec![]);
    assert_eq!(empty.first_id, None);
}

#[test]
fn peek_reads_model_and_stream_only() {
    let body = br#"{"model":"m1","max_tokens":5,"stream":true,"messages":[],"unknown":{"x":1}}"#;
    let p = peek(body).unwrap();
    assert_eq!(p.model.as_deref(), Some("m1"));
    assert!(p.stream);

    let p = peek(br#"{"model":"m2","messages":[]}"#).unwrap();
    assert!(!p.stream);
}

#[test]
fn peek_reads_whether_a_thread_is_set() {
    for (body, thread) in [
        (r#"{"model":"m","thread":{"type":"create"}}"#, true),
        (
            r#"{"model":"m","thread":{"type":"continue","previous_message_id":"msg_1"}}"#,
            true,
        ),
        (r#"{"model":"m","thread":"create"}"#, true),
        (r#"{"model":"m","thread":null}"#, false),
        (r#"{"model":"m","messages":[]}"#, false),
        (
            r#"{"model":"m","thread":{"type":"create"},"thread":null}"#,
            false,
        ),
        (
            r#"{"model":"m","thread":null,"thread":{"type":"create"}}"#,
            true,
        ),
    ] {
        assert_eq!(peek(body.as_bytes()).unwrap().thread, thread, "{body}");
    }
}

#[test]
fn peek_reads_the_effort_and_lets_a_malformed_one_through() {
    let p = peek(br#"{"model":"m1","output_config":{"format":null,"effort":"xhigh"}}"#).unwrap();
    assert_eq!(p.effort.as_deref(), Some("xhigh"));

    for body in [
        br#"{"model":"m1"}"#.as_slice(),
        br#"{"model":"m1","output_config":{"effort":3}}"#.as_slice(),
        br#"{"model":"m1","output_config":"high"}"#.as_slice(),
        br#"{"model":"m1","output_config":{"effort":"low"},"output_config":{}}"#.as_slice(),
    ] {
        let p = peek(body).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(body)));
        assert_eq!(p.effort, None, "{}", String::from_utf8_lossy(body));
    }
}

#[test]
fn peek_rejects_missing_model_and_non_json() {
    assert!(matches!(
        peek(br#"{"messages":[]}"#),
        Err(PeekError::NoModel)
    ));
    assert!(matches!(peek(b"not json"), Err(PeekError::NotJson(_))));
    assert!(matches!(peek(b"[1,2]"), Err(PeekError::NotJson(_))));
}

#[test]
fn peek_rejects_a_body_that_is_not_a_json_object() {
    // serde_json also reads a struct from an array; `rewrite` cannot.
    for body in [
        br#"["m1", true]"#.as_slice(),
        br#"[]"#.as_slice(),
        br#""m1""#.as_slice(),
        br#"42"#.as_slice(),
        br#"null"#.as_slice(),
    ] {
        let err = peek(body).err().unwrap_or_else(|| {
            panic!("accepted {}", String::from_utf8_lossy(body));
        });
        assert!(matches!(err, PeekError::NotJson(_)), "{err}");
    }
}

#[test]
fn rewrite_of_model_preserves_everything_else_in_order() {
    let body = br#"{"model":"exposed","max_tokens":1024,"system":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}],"messages":[{"role":"user","content":"x"}],"metadata":{"user_id":"u"},"temperature":1.0,"big":12345678901234567890}"#;
    let out = unwrapped_rewrite(body, Some("upstream-name"), &[]).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(
        text,
        r#"{"model":"upstream-name","max_tokens":1024,"system":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}],"messages":[{"role":"user","content":"x"}],"metadata":{"user_id":"u"},"temperature":1.0,"big":12345678901234567890}"#
    );
}

#[test]
fn rewrite_drops_paths_and_keeps_order() {
    let body = br#"{"model":"m","context_management":{"edits":[]},"metadata":{"user_id":"u","keep":1},"messages":[]}"#;
    let drop = [
        "context_management".to_owned(),
        "metadata.user_id".to_owned(),
    ];
    let out = unwrapped_rewrite(body, None, &drop).expect("something was dropped");
    assert_eq!(
        std::str::from_utf8(&out).unwrap(),
        r#"{"model":"m","metadata":{"keep":1},"messages":[]}"#
    );

    let out = unwrapped_rewrite(body, Some("up"), &drop).unwrap();
    assert_eq!(
        std::str::from_utf8(&out).unwrap(),
        r#"{"model":"up","metadata":{"keep":1},"messages":[]}"#
    );
}

#[test]
fn rewrite_sets_fields_after_dropping_and_keeps_order() {
    let field = |path: &str, value: Value| BodyField {
        path: path.split('.').map(str::to_owned).collect(),
        value,
    };
    let body = br#"{"model":"m","metadata":{"user_id":"u","keep":1},"messages":[]}"#;
    let fields = [
        field("metadata.user_id", json!("gateway")),
        field("extraData.sessionId", json!("s-1")),
    ];
    let out = rewrite(
        body,
        Some("up"),
        &["metadata".to_owned()],
        &[],
        &fields,
        false,
    )
    .unwrap()
    .expect("fields were set");
    assert_eq!(
        std::str::from_utf8(&out).unwrap(),
        r#"{"model":"up","messages":[],"metadata":{"user_id":"gateway"},"extraData":{"sessionId":"s-1"}}"#,
        "what was dropped is gone before a field is set under it"
    );

    let out = rewrite(body, None, &[], &[], &fields[..1], false)
        .unwrap()
        .expect("a field was set");
    assert_eq!(
        std::str::from_utf8(&out).unwrap(),
        r#"{"model":"m","metadata":{"user_id":"gateway","keep":1},"messages":[]}"#
    );
    assert_eq!(
        rewrite(body, None, &[], &[], &[], false).unwrap(),
        None,
        "nothing to set leaves the bytes alone"
    );
}

#[test]
fn rewrite_reports_a_body_it_cannot_parse_as_a_bad_request() {
    // `peek` skips a value it does not read without measuring its depth;
    // parsing the whole document has a recursion limit.
    let deep = format!(
        "{{\"model\": \"m1\", \"x\": {}{}}}",
        "[".repeat(200),
        "]".repeat(200)
    );
    assert!(
        peek(deep.as_bytes()).is_ok(),
        "the body reaches the rewrite"
    );
    let err = rewrite(deep.as_bytes(), Some("m2"), &[], &[], &[], false)
        .err()
        .unwrap();
    assert!(matches!(err, PeekError::NotJson(_)), "{err}");

    assert!(
        rewrite(deep.as_bytes(), None, &[], &[], &[], false)
            .unwrap()
            .is_none(),
        "nothing to rewrite: the body is forwarded unread"
    );
}

#[test]
fn rewrite_is_a_no_op_when_nothing_matches() {
    let body = br#"{"model":"m","messages":[{"a":1}],"metadata":{"k":1}}"#;
    let drop = [
        "absent".to_owned(),
        "metadata.absent".to_owned(),
        "messages.a".to_owned(),
        "model.x".to_owned(),
    ];
    assert_eq!(unwrapped_rewrite(body, None, &drop), None);
    assert_eq!(unwrapped_rewrite(body, None, &[]), None);
    let out = unwrapped_rewrite(body, Some("up"), &drop).unwrap();
    assert_eq!(
        std::str::from_utf8(&out).unwrap(),
        r#"{"model":"up","messages":[{"a":1}],"metadata":{"k":1}}"#
    );
}

#[test]
fn error_type_from_status_follows_the_api_table() {
    use http::StatusCode;
    for (status, expected) in [
        (400, ErrorType::InvalidRequestError),
        (401, ErrorType::AuthenticationError),
        (403, ErrorType::PermissionError),
        (404, ErrorType::NotFoundError),
        (413, ErrorType::RequestTooLarge),
        (429, ErrorType::RateLimitError),
        (422, ErrorType::ApiError),
        (500, ErrorType::ApiError),
        (503, ErrorType::ApiError),
        (529, ErrorType::ApiError),
    ] {
        assert_eq!(
            ErrorType::from_status(StatusCode::from_u16(status).unwrap()),
            expected,
            "{status}"
        );
    }
}

// ---- unsigned thinking blocks (rewrite)

fn run(body: Value) -> Option<Value> {
    rewrite(
        &serde_json::to_vec(&body).unwrap(),
        None,
        &[],
        &[],
        &[],
        true,
    )
    .expect("a JSON object")
    .map(|b| serde_json::from_slice(&b).unwrap())
}

#[test]
fn unsigned_blocks_go_and_signed_ones_stay() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "router made"},
            {"type": "thinking", "thinking": "anthropic made", "signature": "sig"},
            {"type": "redacted_thinking", "data": "xx"},
            {"type": "text", "text": "hello"}
        ]},
        {"role": "user", "content": [{"type": "text", "text": "more"}]}
    ]});
    assert_eq!(
        run(body).unwrap()["messages"],
        json!([
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "anthropic made", "signature": "sig"},
                {"type": "redacted_thinking", "data": "xx"},
                {"type": "text", "text": "hello"}
            ]},
            {"role": "user", "content": [{"type": "text", "text": "more"}]}
        ])
    );
}

#[test]
fn an_empty_signature_is_what_claude_code_stores_for_router_blocks() {
    let body = json!({"model": "m", "messages": [
        {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "router made", "signature": ""},
            {"type": "text", "text": "hello"}
        ]}
    ]});
    assert_eq!(
        run(body).unwrap()["messages"][0]["content"],
        json!([{"type": "text", "text": "hello"}])
    );
}

#[test]
fn an_assistant_turn_left_empty_is_dropped() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": [{"type": "thinking", "thinking": "only"}]},
        {"role": "user", "content": "again"}
    ]});
    assert_eq!(
        run(body).unwrap()["messages"],
        json!([{"role": "user", "content": "hi"}, {"role": "user", "content": "again"}])
    );
}

#[test]
fn untouched_bodies_are_not_rewritten() {
    assert_eq!(
        run(json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]})),
        None
    );
    assert_eq!(
        run(
            json!({"model": "m", "messages": [{"role": "assistant", "content": [
            {"type": "thinking", "thinking": "t", "signature": "s"}]}]})
        ),
        None
    );
    assert_eq!(
        run(json!({"model": "m", "messages": [{"role": "user", "content": "the word thinking"}]})),
        None
    );
    assert_eq!(rewrite(b"{}", None, &[], &[], &[], true).unwrap(), None);
}

// ---- tool call ids (rewrite, ADR-0013)

#[test]
fn tool_call_ids_outside_the_accepted_form_are_rewritten_in_pairs() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "read it"},
        {"role": "assistant", "content": [
            {"type": "text", "text": "functions.read:0 stays in text"},
            {"type": "tool_use", "id": "functions.read:0", "name": "read", "input": {}},
            {"type": "tool_use", "id": "call_ok-1", "name": "read", "input": {}}
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "functions.read:0", "content": "a"},
            {"type": "tool_result", "tool_use_id": "call_ok-1", "content": "b"}
        ]},
        {"role": "assistant", "content": [
            {"type": "server_tool_use", "id": "srvtoolu.kept", "name": "web_search", "input": {}}
        ]}
    ]});
    let messages = run(body).unwrap()["messages"].clone();
    assert_eq!(
        messages[1]["content"][0]["text"],
        "functions.read:0 stays in text"
    );
    assert_eq!(messages[1]["content"][1]["id"], "functions_read_0");
    assert_eq!(messages[1]["content"][2]["id"], "call_ok-1");
    assert_eq!(messages[2]["content"][0]["tool_use_id"], "functions_read_0");
    assert_eq!(messages[2]["content"][1]["tool_use_id"], "call_ok-1");
    assert_eq!(messages[3]["content"][0]["id"], "srvtoolu.kept");
}

#[test]
fn accepted_tool_call_ids_leave_the_body_alone() {
    let body = json!({"model": "m", "messages": [
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_01AbC", "name": "read", "input": {}}
        ]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_01AbC"}]}
    ]});
    assert_eq!(run(body.clone()), None);
    let mut foreign = body;
    foreign["messages"][0]["content"][0]["id"] = json!("functions.read:0");
    assert_eq!(
        rewrite(
            &serde_json::to_vec(&foreign).unwrap(),
            None,
            &[],
            &[],
            &[],
            false
        )
        .unwrap(),
        None,
        "a body for an openai backend keeps its ids"
    );
}

#[test]
fn summary_names_the_last_prompt_without_reminders_or_tool_results() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": [
            {"type": "text", "text": "<system-reminder>\nContext.\n</system-reminder>"},
            {"type": "text", "text": "What is in\n  hostname.txt?"}
        ]},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "fixture-host"},
            {"type": "text", "text": "<system-reminder>Only a reminder.</system-reminder>"}
        ]},
        {"role": "system", "content": "Mid-conversation system text."}
    ]});
    assert_eq!(
        summarize(body.to_string().as_bytes()),
        RequestSummary {
            messages: 4,
            prompt: Some("What is in hostname.txt?".to_owned()),
            step: Some("returns Read".to_owned()),
            answers: true,
        }
    );
}

#[test]
fn summary_prompt_is_one_cut_line_and_absent_without_user_text() {
    let long = format!("{}\n{}", "a".repeat(150), "b".repeat(150));
    let body = json!({"model": "m", "messages": [{"role": "user", "content": long}]});
    let prompt = summarize(body.to_string().as_bytes()).prompt.unwrap();
    assert_eq!(prompt.chars().count(), 201, "{prompt}");
    assert!(prompt.starts_with(&format!("{} b", "a".repeat(150))) && prompt.ends_with('…'));

    let body = json!({"model": "m", "messages": [{"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": "t1", "content": "out"}
    ]}]});
    assert_eq!(
        summarize(body.to_string().as_bytes()),
        RequestSummary {
            messages: 1,
            prompt: None,
            step: Some("returns tool".to_owned()),
            answers: true,
        }
    );
    assert_eq!(summarize(b"not json"), RequestSummary::default());
    assert_eq!(
        summarize(br#"{"model": "m", "messages": 3}"#),
        RequestSummary::default()
    );
}

#[test]
fn summary_takes_a_message_sent_while_the_model_worked_as_the_prompt() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "Fix the build."},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
            {"type": "text", "text": "<system-reminder>\nThe user sent a new message while you were working:\nAlso run the tests.\n</system-reminder>"}
        ]}
    ]});
    let summary = summarize(body.to_string().as_bytes());
    assert_eq!(summary.prompt.as_deref(), Some("Also run the tests."));
    assert_eq!(summary.step, None, "the request carries its prompt");
}

/// Claude Code sends its interruption notice as a text block of the user
/// message that carries the next prompt.
#[test]
fn summary_leaves_out_the_notice_of_an_interrupted_request() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "Fix the build."},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "rejected"},
            {"type": "text", "text": "[Request interrupted by user for tool use]"},
            {"type": "text", "text": "Run it on this branch."},
            {"type": "text", "text": "[Request interrupted by user]"},
            {"type": "text", "text": "Then commit."}
        ]}
    ]});
    let summary = summarize(body.to_string().as_bytes());
    assert_eq!(
        summary.prompt.as_deref(),
        Some("Run it on this branch. Then commit.")
    );
    assert_eq!(summary.step, None);

    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "Fix the build."},
        {"role": "assistant", "content": "Working on it."},
        {"role": "user", "content": [{"type": "text", "text": "[Request interrupted by user]"}]}
    ]});
    let summary = summarize(body.to_string().as_bytes());
    assert_eq!(summary.prompt.as_deref(), Some("Fix the build."));
    assert_eq!(summary.step.as_deref(), Some("interrupted"));
}

/// Every request of a turn after the first answers tool calls; it keeps the
/// turn's prompt and says what it sends instead.
#[test]
fn summary_tells_a_request_that_returns_tool_results_from_the_one_that_asks() {
    let turn = |last: Value| {
        json!({"model": "m", "messages": [
            {"role": "user", "content": "Fix the build."},
            {"role": "assistant", "content": [
                {"type": "text", "text": "Looking."},
                {"type": "tool_use", "id": "t1", "name": "Read", "input": {}},
                {"type": "tool_use", "id": "t2", "name": "Bash", "input": {}},
                {"type": "tool_use", "id": "t3", "name": "Read", "input": {}}
            ]},
            last
        ]})
    };
    let summary = summarize(
        turn(json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "a"},
            {"type": "tool_result", "tool_use_id": "t2", "content": "b"},
            {"type": "tool_result", "tool_use_id": "t3", "content": "c"},
            {"type": "tool_result", "tool_use_id": "unknown", "content": "d"},
            {"type": "text", "text": "<system-reminder>A reminder.</system-reminder>"}
        ]}))
        .to_string()
        .as_bytes(),
    );
    assert_eq!(summary.prompt.as_deref(), Some("Fix the build."));
    assert_eq!(summary.step.as_deref(), Some("returns Read ×2, Bash, tool"));

    let summary = summarize(
        turn(json!({"role": "assistant", "content": "Partial"}))
            .to_string()
            .as_bytes(),
    );
    assert_eq!(summary.step.as_deref(), Some("assistant prefill"));

    let summary = summarize(
        turn(json!({"role": "user", "content": [
            {"type": "text", "text": "<system-reminder>Only this.</system-reminder>"}
        ]}))
        .to_string()
        .as_bytes(),
    );
    assert_eq!(summary.step.as_deref(), Some("system reminder"));
}

/// A tool result is named by its call and a hint from the call's input, so
/// the requests of one turn read apart.
#[test]
fn summary_names_tool_results_by_what_each_call_did() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "Fix the build."},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test --all", "description": "Run the tests"}},
            {"type": "tool_use", "id": "t2", "name": "Read", "input": {"file_path": "/work/anthroxy/src/anthropic/summary.rs"}},
            {"type": "tool_use", "id": "t3", "name": "Grep", "input": {"pattern": "fn summarize"}},
            {"type": "tool_use", "id": "t4", "name": "Bash", "input": {"command": "git status\n--short"}},
            {"type": "tool_use", "id": "t5", "name": "TodoWrite", "input": {"todos": []}}
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
            {"type": "tool_result", "tool_use_id": "t2", "content": "ok"},
            {"type": "tool_result", "tool_use_id": "t3", "content": "ok"},
            {"type": "tool_result", "tool_use_id": "t4", "content": "ok"},
            {"type": "tool_result", "tool_use_id": "t5", "content": "ok"}
        ]}
    ]});
    assert_eq!(
        summarize(body.to_string().as_bytes()).step.as_deref(),
        Some("returns Bash Run the tests, Read summary.rs, Grep fn summarize +2 more")
    );

    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "Fix the build."},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "git status\n--short"}}
        ]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]}
    ]});
    assert_eq!(
        summarize(body.to_string().as_bytes()).step.as_deref(),
        Some("returns Bash git status")
    );
}

/// Claude Code sends slash and shell commands, their output, background task
/// notices, hook feedback and a compaction summary as user text. A command the
/// user typed is a prompt; the rest is not.
#[test]
fn summary_reads_claude_code_notices_as_what_they_are() {
    let body = |messages: Value| {
        summarize(
            json!({"model": "m", "messages": messages})
                .to_string()
                .as_bytes(),
        )
    };

    let summary = body(json!([
        {"role": "user", "content": [
            {"type": "text", "text": "<local-command-caveat>Caveat: The messages below were generated by the user while running local commands.</local-command-caveat>"},
            {"type": "text", "text": "<command-name>/goal</command-name>\n            <command-message>goal</command-message>\n            <command-args>ship the release</command-args>"},
            {"type": "text", "text": "<local-command-stdout>Goal set: ship the release</local-command-stdout>"},
            {"type": "text", "text": "A session-scoped Stop hook is now active with condition: \"ship the release\"."}
        ]}
    ]));
    assert_eq!(summary.prompt.as_deref(), Some("/goal ship the release"));
    assert_eq!(summary.step, None);

    // A prompt command's text follows it in the same message; a local
    // command's output ends the command, and what the user typed next stays.
    let summary = body(json!([
        {"role": "user", "content": [
            {"type": "text", "text": "<command-message>simplify</command-message>\n<command-name>/simplify</command-name>\n<command-args>code size</command-args>"},
            {"type": "text", "text": "Review target: `code size`\n\nYou are improving the quality of the changed code."}
        ]}
    ]));
    assert_eq!(summary.prompt.as_deref(), Some("/simplify code size"));
    assert_eq!(summary.step, None);
    let summary = body(json!([
        {"role": "user", "content": [
            {"type": "text", "text": "<local-command-caveat>Caveat: local commands.</local-command-caveat>"},
            {"type": "text", "text": "<command-name>/effort</command-name>\n<command-message>effort</command-message>\n<command-args>high</command-args>"},
            {"type": "text", "text": "<local-command-stdout>Set effort level to high</local-command-stdout>"},
            {"type": "text", "text": "Now fix it."}
        ]}
    ]));
    assert_eq!(summary.prompt.as_deref(), Some("/effort high Now fix it."));

    let summary = body(json!([
        {"role": "user", "content": "<command-name>/clear</command-name>\n <command-message>clear</command-message>\n <command-args></command-args>"}
    ]));
    assert_eq!(summary.prompt.as_deref(), Some("/clear"));

    let summary = body(json!([
        {"role": "user", "content": [
            {"type": "text", "text": "<bash-input> git status</bash-input>"},
            {"type": "text", "text": "<bash-stdout>clean</bash-stdout><bash-stderr></bash-stderr>"}
        ]}
    ]));
    assert_eq!(summary.prompt.as_deref(), Some("! git status"));
    assert_eq!(summary.step, None);

    // What a notice does to the turn: one Claude Code adds to a turn already
    // running leaves its prompt naming what the request is for; one that wakes
    // the model with nothing typed opens a turn of its own, and the prompt
    // above it belongs to the turn before.
    for (notice, label, wakes) in [
        (
            "<local-command-stdout>Set effort level to high</local-command-stdout>",
            "command output",
            false,
        ),
        (
            "Base directory for this skill: /home/u/.claude/skills/diagnose\n\n# Diagnose",
            "skill",
            false,
        ),
        (
            "[Image: original 1400x2175, displayed at 1287x2000. Multiply coordinates by 1.09 to map to original image.]",
            "image note",
            false,
        ),
        (
            "<ide_opened_file>The user opened the file /w/CLAUDE.md in the IDE.</ide_opened_file>",
            "ide context",
            false,
        ),
        (
            "<ide_selection>The user selected lines 1 to 3.</ide_selection>",
            "ide context",
            false,
        ),
        (
            "Stop hook feedback:\n[ship it]: not done yet",
            "hook feedback",
            true,
        ),
        (
            "Goal check-in: «ship it» is still active",
            "goal check-in",
            true,
        ),
        ("A session-scoped Stop hook is now active", "goal set", true),
        (
            "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n</task-notification>",
            "task notification",
            true,
        ),
        ("Continue from where you left off.", "continue", true),
        (
            "[Your previous response had no visible output. Please continue and produce a user-visible response.]",
            "continue",
            true,
        ),
        (
            "Another Claude session sent a message:\n\nready",
            "agent message",
            true,
        ),
    ] {
        let summary = body(json!([
            {"role": "user", "content": "Fix the build."},
            {"role": "assistant", "content": "Done."},
            {"role": "user", "content": notice}
        ]));
        let kept = (!wakes).then_some("Fix the build.");
        assert_eq!(summary.prompt.as_deref(), kept, "{notice}");
        assert_eq!(summary.step.as_deref(), Some(label), "{notice}");
        assert!(!summary.answers, "{notice}");
    }

    // The same notice delivered with tool results is the running turn being
    // told something, not a turn of its own.
    let summary = body(json!([
        {"role": "user", "content": "Fix the build."},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Edit", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
            {"type": "text", "text": "<task-notification>\n<status>completed</status>\n</task-notification>"}
        ]}
    ]));
    assert_eq!(summary.prompt.as_deref(), Some("Fix the build."));
    assert_eq!(
        summary.step.as_deref(),
        Some("returns Edit · task notification")
    );

    let summary = body(json!([
        {"role": "user", "content": "This session is being continued from a previous conversation that ran out of context."},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Edit", "input": {}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
            {"type": "text", "text": "<task-notification>\n<status>completed</status>\n</task-notification>"}
        ]}
    ]));
    assert_eq!(summary.prompt, None, "a compaction summary is no prompt");
    assert_eq!(
        summary.step.as_deref(),
        Some("returns Edit · task notification")
    );

    let summary = body(json!([
        {"role": "user", "content": "please explain what <task-notification> means"}
    ]));
    assert_eq!(
        summary.prompt.as_deref(),
        Some("please explain what <task-notification> means"),
        "a tag inside the user's own words is text"
    );
}

#[test]
fn summary_keeps_text_after_a_reminder_tag_that_never_closes() {
    let body = json!({"model": "m", "messages": [
        {"role": "user", "content": "why does <system-reminder> show up in my log?"}
    ]});
    assert_eq!(
        summarize(body.to_string().as_bytes()).prompt.as_deref(),
        Some("why does <system-reminder> show up in my log?")
    );
}

#[test]
fn summary_reads_past_messages_and_blocks_it_cannot_make_sense_of() {
    let body = json!({"model": "m", "messages": [
        null,
        {"role": null, "content": "no role"},
        {"role": "user", "content": [
            {"type": null, "text": "no type"},
            {"type": "text", "text": null},
            {"type": "text", "text": "the prompt"}
        ]},
        7
    ]});
    assert_eq!(
        summarize(body.to_string().as_bytes()),
        RequestSummary {
            messages: 4,
            prompt: Some("the prompt".to_owned()),
            step: None,
            answers: false,
        }
    );
}

/// The console reads the same notices out of a body the router never parsed
/// for it — a recording whose `meta.json` is gone — and names a call by the
/// same input fields, so it carries its own copy of the tables. A copy kept
/// by hand drifts; this is what holds it.
#[test]
fn the_console_carries_the_same_tables() {
    const SCRIPT: &str = include_str!("../server/handlers/console/assets/recordings.js");

    let expected: Vec<&str> = NOTICES
        .iter()
        .flat_map(|(start, label)| [*start, *label])
        .collect();
    assert_eq!(
        js_strings(SCRIPT, "const NOTICES = ["),
        expected,
        "recordings.js NOTICES differs from the router's"
    );
    assert_eq!(
        js_strings(SCRIPT, "const WAKING = ["),
        WAKING,
        "recordings.js WAKING differs from the router's"
    );
    assert_eq!(
        js_strings(SCRIPT, "const HINTS = ["),
        HINTS,
        "recordings.js HINTS differs from the router's"
    );
}

/// Every double-quoted string of the array literal `opening` opens, in order.
/// The tables it reads hold no escape, and a string carrying one would be read
/// wrong rather than at all.
fn js_strings<'a>(script: &'a str, opening: &str) -> Vec<&'a str> {
    let at = script
        .find(opening)
        .unwrap_or_else(|| panic!("recordings.js has no `{opening}`"));
    let body = &script[at + opening.len()..];
    let end = body
        .find("\n];")
        .expect("the array literal is never closed");
    let mut strings = Vec::new();
    let mut rest = &body[..end];
    while let Some(open) = rest.find('"') {
        let after = &rest[open + 1..];
        let close = after.find('"').expect("a string is never closed");
        let text = &after[..close];
        assert!(!text.contains('\\'), "escape in {text:?}: read it by hand");
        strings.push(text);
        rest = &after[close + 1..];
    }
    strings
}

#[test]
fn params_count_what_a_request_carries_and_read_its_thinking() {
    let body = br#"{"model":"m","max_tokens":32000,"thinking":{"type":"enabled","budget_tokens":31999},
        "system":[{"type":"text","text":"a"},{"type":"text","text":"b"}],
        "tools":[{"name":"Read"},{"name":"mcp__github__search"},{"type":"web_search_20250305","name":"web_search"}],
        "messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"},{"role":"user","content":"go"}]}"#;
    assert_eq!(
        params(body),
        RequestParams {
            bytes: body.len() as u64,
            max_tokens: Some(32000),
            thinking: Some("enabled".into()),
            thinking_budget: Some(31999),
            messages: 3,
            tools: 3,
            mcp_tools: 1,
            system_blocks: 2,
        }
    );

    let adaptive = params(
        br#"{"model":"m","system":"one string","thinking":{"type":"adaptive"},"messages":[]}"#,
    );
    assert_eq!(
        (
            adaptive.thinking.as_deref(),
            adaptive.thinking_budget,
            adaptive.system_blocks
        ),
        (Some("adaptive"), None, 1)
    );

    let odd = params(br#"{"model":"m","max_tokens":"lots","thinking":true,"tools":{},"system":7,"messages":"x"}"#);
    assert_eq!(
        odd,
        RequestParams {
            bytes: odd.bytes,
            ..RequestParams::default()
        }
    );
    assert_eq!(
        params(b"[1]"),
        RequestParams {
            bytes: 3,
            ..RequestParams::default()
        }
    );
}
