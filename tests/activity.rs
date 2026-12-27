//! What the router remembers about each exchange: in memory for the
//! console, and one statistics line per `/v1/messages` request.

mod support;

use std::path::Path;
use std::time::Duration;

use anthroxy::activity::{ExchangeView, Outcome};
use anthroxy::anthropic::TokenUsage;
use anthroxy::config::BackendKind;
use anthroxy::stats::StatsRecord;
use axum::body::Body;
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{Value, json};
use support::mock_upstream::{echo, json_response};
use support::openai::{chunk, config_with_openai_backend, sse_response, usage_and_done};
use support::router::{TOKEN, config_with_backend, messages_body};
use support::{MockUpstream, TestRouter};

const ANTHROPIC_SSE: &str = concat!(
    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"mock-fast-v1\",\"usage\":{\"input_tokens\":12,\"cache_read_input_tokens\":300,\"cache_creation_input_tokens\":4,\"output_tokens\":1}}}\n\n",
    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"secret answer\"}}\n\n",
    "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":9}}\n\n",
    "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
);

fn sse(body: &'static str) -> Response {
    Response::builder()
        .status(200)
        .header("content-type", "text/event-stream")
        .body(Body::from(body))
        .unwrap()
}

fn stats_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    files
}

fn read_stats(dir: &Path) -> Vec<StatsRecord> {
    stats_files(dir)
        .iter()
        .flat_map(|path| {
            std::fs::read_to_string(path)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect::<Vec<StatsRecord>>()
        })
        .collect()
}

async fn stats_records(dir: &Path, count: usize) -> Vec<StatsRecord> {
    for _ in 0..300 {
        let records = read_stats(dir);
        if records.len() >= count {
            return records;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "statistics never reached {count} record(s): {:?}",
        read_stats(dir)
    );
}

async fn finished(router: &TestRouter, id: &str) -> ExchangeView {
    for _ in 0..300 {
        if let Some(view) = router.reload.activity.find(id)
            && view.outcome.is_some()
        {
            return view;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "exchange {id} never finished: {:?}",
        router.reload.activity.find(id)
    );
}

fn request_id(res: &reqwest::Response) -> String {
    res.headers()["x-request-id"].to_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_streamed_exchange_is_tracked_and_persisted_with_its_usage() {
    let upstream = MockUpstream::start(|_| sse(ANTHROPIC_SSE)).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let mut body = messages_body("claude-haiku-4-5");
    body["stream"] = json!(true);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    let id = request_id(&res);
    assert_eq!(
        res.text().await.unwrap(),
        ANTHROPIC_SSE,
        "relayed byte for byte"
    );

    let view = finished(&router, &id).await;
    assert_eq!(view.outcome, Some(Outcome::Complete));
    assert_eq!(view.model.as_deref(), Some("fast"));
    assert_eq!(view.backend.as_deref(), Some("mock"));
    assert_eq!(view.matched, Some("alias"));
    assert_eq!(view.status, Some(200));
    assert!(view.peer.is_some() && view.ttfb_ms.is_some());
    let usage = Some(TokenUsage {
        input: Some(12),
        output: Some(9),
        cache_read: 300,
        cache_creation: 4,
        cache_reported: true,
    });
    assert_eq!(view.usage, usage);
    assert_eq!(view.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(view.session, None);

    let records = stats_records(&router.stats_dir, 1).await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, id);
    assert_eq!(records[0].usage, usage);
    assert_eq!(records[0].model.as_deref(), Some("fast"));
    assert_eq!(records[0].upstream_model.as_deref(), Some("mock-fast-v1"));
    let text = std::fs::read_to_string(&stats_files(&router.stats_dir)[0]).unwrap();
    assert!(
        !text.contains("secret answer") && !text.contains("\"u1\""),
        "no content in statistics: {text}"
    );
}

#[tokio::test]
async fn a_claude_code_session_id_is_kept_on_the_exchange() {
    let upstream = MockUpstream::start(|_| sse(ANTHROPIC_SSE)).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("claude-haiku-4-5"))
        .header("x-claude-code-session-id", "sess-abc-123")
        .header("user-agent", "claude-cli/2.1.4 (external, cli)")
        .header(
            "anthropic-beta",
            "oauth-2025-04-20,interleaved-thinking-2025-05-14",
        )
        .header(
            "anthropic-beta",
            " interleaved-thinking-2025-05-14, context-1m-2025-08-07",
        )
        .send()
        .await
        .unwrap();
    let id = request_id(&res);
    let _ = res.text().await.unwrap();
    let view = finished(&router, &id).await;
    assert_eq!(view.session.as_deref(), Some("sess-abc-123"));
    assert_eq!(
        view.client.as_deref(),
        Some("claude-cli/2.1.4 (external, cli)")
    );
    assert_eq!(
        view.betas,
        [
            "oauth-2025-04-20",
            "interleaved-thinking-2025-05-14",
            "context-1m-2025-08-07"
        ],
        "every header, each flag once"
    );
}

#[tokio::test]
async fn the_effort_asked_for_is_kept_on_the_exchange_and_in_statistics() {
    let upstream = MockUpstream::start(|_| sse(ANTHROPIC_SSE)).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let mut body = messages_body("fast");
    body["output_config"] = json!({"effort": "xhigh"});
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    let id = request_id(&res);
    let _ = res.text().await.unwrap();
    let view = finished(&router, &id).await;
    assert_eq!(view.effort.as_deref(), Some("xhigh"));

    let records = stats_records(&router.stats_dir, 1).await;
    assert_eq!(records[0].effort.as_deref(), Some("xhigh"));
}

#[tokio::test]
async fn the_turn_is_kept_on_the_exchange_without_a_body_log() {
    let upstream = MockUpstream::start(|_| sse(ANTHROPIC_SSE)).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let mut body = messages_body("fast");
    body["messages"] = json!([
        {"role": "user", "content": "fix the flaky test"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "/src/lib.rs"}}
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "toolu_1", "content": "fn main() {}"}
        ]}
    ]);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    let id = request_id(&res);
    let _ = res.text().await.unwrap();
    let view = finished(&router, &id).await;
    assert_eq!(view.prompt.as_deref(), Some("fix the flaky test"));
    assert_eq!(
        (
            view.params.messages,
            view.params.max_tokens,
            view.params.bytes
        ),
        (3, Some(16), body.to_string().len() as u64),
        "{view:?}"
    );
    assert!(
        view.step
            .as_deref()
            .is_some_and(|step| step.starts_with("returns Read")),
        "{view:?}"
    );
    assert!(view.answers);

    stats_records(&router.stats_dir, 1).await;
    let text = std::fs::read_to_string(&stats_files(&router.stats_dir)[0]).unwrap();
    assert!(!text.contains("flaky"), "no prompt in statistics: {text}");
}

#[tokio::test]
async fn an_unknown_model_is_tallied_tracked_and_persisted() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("ghost"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let view = finished(&router, &request_id(&res)).await;
    assert_eq!(
        (view.status, view.outcome),
        (Some(404), Some(Outcome::Error))
    );
    assert!(view.error.as_deref().unwrap().contains("ghost"), "{view:?}");
    let names = router.reload.activity.names();
    assert_eq!(names.len(), 1);
    assert_eq!((names[0].name.as_str(), names[0].unknown), ("ghost", 1));

    let records = stats_records(&router.stats_dir, 1).await;
    assert_eq!(
        (records[0].status, records[0].model.clone()),
        (Some(404), None)
    );
    assert_eq!(records[0].requested_model.as_deref(), Some("ghost"));
}

/// What the 404 for `model` hints at, with `config` in force.
async fn unknown_model_hint(config: &str, model: &str) -> (String, Option<String>) {
    let router = TestRouter::start(config).await;
    let res = router
        .post("/v1/messages", &messages_body(model))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let view = finished(&router, &request_id(&res)).await;
    assert_eq!(view.hints.len(), 1, "{view:?}");
    let hint = view.hints[0].clone();
    (hint.summary, hint.snippet)
}

#[tokio::test]
async fn an_unknown_model_hints_at_the_aliases_of_the_entry_that_can_serve_it() {
    let several = config_with_backend("http://127.0.0.1:1", "");
    let (summary, snippet) = unknown_model_hint(&several, "ghost").await;
    assert!(
        summary.contains("\"ghost\"") && summary.contains("`aliases`"),
        "{summary}"
    );
    assert!(summary.contains("`routing.default_model`"), "{summary}");
    assert_eq!(
        snippet, None,
        "which of the two models is not the router's guess"
    );

    let at = several.find("[[models]]\nid = \"smart\"").unwrap();
    let one = &several[..at];
    let (summary, snippet) = unknown_model_hint(one, "ghost").await;
    assert!(summary.contains("`fast`"), "{summary}");
    let snippet = snippet.expect("one model is the only one it can be");
    assert_eq!(
        snippet,
        "# in the [[models]] entry with id = \"fast\"\naliases = [\"claude-haiku-4-5\", \"ghost\"]"
    );
    let applied = one.replace("aliases = [\"claude-haiku-4-5\"]", &snippet);
    let config = anthroxy::config::Config::parse(&applied, |_| None).expect("the fragment pastes");
    assert_eq!(config.models[0].aliases, ["claude-haiku-4-5", "ghost"]);
}

#[tokio::test]
async fn a_model_name_no_alias_should_hold_gets_no_fragment() {
    let several = config_with_backend("http://127.0.0.1:1", "");
    let at = several.find("[[models]]\nid = \"smart\"").unwrap();
    for name in [
        "g".repeat(5_000),
        "ghost\nforged".to_owned(),
        " ".to_owned(),
    ] {
        let (summary, snippet) = unknown_model_hint(&several[..at], &name).await;
        assert_eq!(snippet, None);
        assert!(summary.len() < 400 && !summary.contains('\n'), "{summary}");
    }
}

#[tokio::test]
async fn an_upstream_error_keeps_its_body_and_a_drop_fields_hint() {
    let upstream = MockUpstream::start(|_| {
        json_response(
            400,
            json!({"object": "error", "message": "[{'type': 'extra_forbidden', 'loc': ('body', 'future_field'), 'msg': 'Extra inputs are not permitted'}]", "type": "BadRequestError", "code": 400}),
        )
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let view = finished(&router, &request_id(&res)).await;
    assert_eq!(view.outcome, Some(Outcome::Error));
    assert!(
        view.error_body
            .as_deref()
            .unwrap()
            .contains("extra_forbidden")
    );
    assert_eq!(view.hints.len(), 1, "{view:?}");
    assert_eq!(
        view.hints[0].snippet.as_deref(),
        Some("[backends.mock]\ndrop_fields = [\"future_field\"]")
    );
}

#[tokio::test]
async fn an_openai_stream_reports_the_usage_the_client_received() {
    let upstream = MockUpstream::start(|_| {
        let mut frames = vec![
            chunk(json!({"role": "assistant", "content": "hi"}), None),
            chunk(json!({}), Some("stop")),
        ];
        frames.extend(usage_and_done(21, 8));
        sse_response(frames, Duration::ZERO)
    })
    .await;
    let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
    let mut body = messages_body("qwen");
    body["stream"] = json!(true);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    let id = request_id(&res);
    assert!(res.text().await.unwrap().contains("message_stop"));
    let view = finished(&router, &id).await;
    assert_eq!(view.kind, Some(BackendKind::OpenAi));
    assert_eq!(view.outcome, Some(Outcome::Complete));
    assert_eq!(view.stop_reason.as_deref(), Some("end_turn"));
    assert_eq!(
        view.usage,
        Some(TokenUsage {
            input: Some(21),
            output: Some(8),
            ..TokenUsage::default()
        })
    );
    assert_eq!(
        stats_records(&router.stats_dir, 1).await[0].usage,
        view.usage
    );
}

/// vLLM's `--enable-force-include-usage` puts usage on every chunk.
#[tokio::test]
async fn usage_on_the_first_chunk_opens_the_message_and_outlives_a_failed_stream() {
    for (usage, client, tracked) in [
        (
            json!({"prompt_tokens": 18000, "completion_tokens": 0, "total_tokens": 18000,
                   "prompt_tokens_details": {"cached_tokens": 15000}}),
            json!({"input_tokens": 3000, "output_tokens": 0,
                   "cache_read_input_tokens": 15000, "cache_creation_input_tokens": 0}),
            Some(TokenUsage {
                input: Some(3000),
                output: None,
                cache_read: 15000,
                cache_creation: 0,
                cache_reported: true,
            }),
        ),
        (
            Value::Null,
            json!({"input_tokens": 0, "output_tokens": 0}),
            None,
        ),
    ] {
        let upstream = MockUpstream::start(move |_| {
            let first = json!({"id": "chatcmpl-1", "model": "qwen", "usage": usage,
                "choices": [{"index": 0, "delta": {"role": "assistant", "content": "hi"}}]});
            sse_response(
                vec![
                    format!("data: {first}\n\n"),
                    "data: {\"error\":{\"message\":\"gone\"}}\n\n".to_owned(),
                ],
                Duration::ZERO,
            )
        })
        .await;
        let router = TestRouter::start(&config_with_openai_backend(&upstream.url(), "")).await;
        let mut body = messages_body("qwen");
        body["stream"] = json!(true);
        let res = router.post("/v1/messages", &body).send().await.unwrap();
        let id = request_id(&res);
        let text = res.text().await.unwrap();
        let start: Value = text
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).unwrap())
            .unwrap();
        assert_eq!(start["type"], "message_start");
        assert_eq!(start["message"]["usage"], client);
        let view = finished(&router, &id).await;
        assert_eq!(view.outcome, Some(Outcome::Error));
        assert_eq!(view.usage, tracked);
    }
}

#[tokio::test]
async fn count_tokens_is_tracked_but_not_persisted() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages/count_tokens", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    let counted = request_id(&res);
    let _ = res.text().await;
    finished(&router, &counted).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    let message = request_id(&res);
    let _ = res.text().await;

    let records = stats_records(&router.stats_dir, 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let records_later = read_stats(&router.stats_dir);
    assert_eq!(records.len(), 1);
    assert_eq!(records_later.len(), 1);
    assert_eq!(records[0].id, message);
    let recent: Vec<String> = router
        .reload
        .activity
        .recent()
        .iter()
        .map(|v| v.id.clone())
        .collect();
    assert!(recent.contains(&counted), "{recent:?}");
}

#[tokio::test]
async fn disabled_statistics_write_nothing() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!(
        "\n[stats]\nenabled = false\ndir = \"{}\"\n",
        dir.path().join("stats").display()
    );
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    let id = request_id(&res);
    let _ = res.text().await;
    finished(&router, &id).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!dir.path().join("stats").exists());
}

#[tokio::test]
async fn a_recorded_exchange_names_its_recording() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!(
        "\n[logging]\nbody_dir = \"{}\"\n",
        dir.path().join("bodies").display()
    );
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    let id = request_id(&res);
    let _ = res.text().await;
    let view = finished(&router, &id).await;
    let entry = view.recording.expect("a recorded exchange names its entry");
    assert!(entry.ends_with(&id), "{entry}");
    // The recorder creates the entry off the request path.
    let recorded = dir.path().join("bodies").join(&entry);
    for _ in 0..300 {
        if recorded.is_dir() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the recording never appeared at {}", recorded.display());
}

#[tokio::test]
async fn how_the_model_name_matched_is_persisted() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(
        &upstream.url(),
        "\n[routing]\ndefault_model = \"fast\"\n",
    ))
    .await;
    for model in ["smart", "claude-haiku-4-5", "claude-opus-9"] {
        let res = router
            .post("/v1/messages", &messages_body(model))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{model}");
        let _ = res.text().await;
    }
    let mut seen: Vec<(String, Option<String>)> = stats_records(&router.stats_dir, 3)
        .await
        .into_iter()
        .map(|r| (r.requested_model.unwrap(), r.matched))
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            ("claude-haiku-4-5".to_owned(), Some("alias".to_owned())),
            ("claude-opus-9".to_owned(), Some("default".to_owned())),
            ("smart".to_owned(), Some("exact".to_owned())),
        ]
    );
}

#[tokio::test]
async fn a_credential_re_acquired_after_a_401_is_tracked_and_persisted() {
    let upstream = MockUpstream::start(|received| {
        if received.header("authorization") == Some("Bearer tok2") {
            echo(received)
        } else {
            json_response(
                401,
                json!({"type":"error","error":{"type":"authentication_error","message":"stale"}}),
            )
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let counter = dir.path().join("n");
    std::fs::write(&counter, "0").unwrap();
    let command = format!(
        "n=$(cat {c}); n=$((n+1)); echo $n > {c}; echo tok$n",
        c = counter.display()
    );
    let config = config_with_backend(&upstream.url(), "").replace(
        r#"credential = { kind = "static", value = "backend-secret-key" }"#,
        &format!(r#"credential = {{ kind = "command", command = '{command}' }}"#),
    );
    let router = TestRouter::start(&config).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    let id = request_id(&res);
    assert_eq!(res.status(), 200);
    let _ = res.text().await;

    let view = finished(&router, &id).await;
    assert_eq!(view.attempts, Some(2));
    assert!(view.credential_refreshed, "{view:?}");
    let records = stats_records(&router.stats_dir, 1).await;
    assert!(records[0].credential_refreshed, "{:?}", records[0]);
}

#[tokio::test]
async fn a_request_that_never_connected_keeps_its_attempts() {
    let extra = "\n[upstream]\nretries = 2\nretry_backoff = \"1ms\"\n";
    let router = TestRouter::start(&config_with_backend("http://127.0.0.1:1", extra)).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    let view = finished(&router, &request_id(&res)).await;
    assert_eq!(view.attempts, Some(3));
    let records = stats_records(&router.stats_dir, 1).await;
    assert_eq!(records[0].attempts, Some(3));
}

/// Sends `body` in two halves `gap` apart, and reads the whole response.
async fn upload_slowly(router: &TestRouter, body: &str, gap: Duration) -> reqwest::Response {
    let (first, second) = body.split_at(body.len() / 2);
    let halves = [first.to_owned(), second.to_owned()];
    let halves = futures_util::stream::iter(halves.into_iter().enumerate()).then(
        move |(i, half)| async move {
            tokio::time::sleep(gap * i as u32).await;
            Ok::<_, std::io::Error>(half)
        },
    );
    router
        .http
        .post(format!("http://{}/v1/messages", router.addr))
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(reqwest::Body::wrap_stream(halves))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_time_to_the_headers_counts_from_the_requests_arrival() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("\n[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;
    let body = messages_body("fast").to_string();
    let res = upload_slowly(&router, &body, Duration::from_millis(200)).await;
    assert_eq!(res.status(), 200);
    let view = finished(&router, &request_id(&res)).await;
    assert!(view.latency_ms >= Some(200), "{view:?}");
    assert!(view.latency_ms <= view.ttfb_ms, "{view:?}");

    let meta = dir.path().join(view.recording.unwrap()).join("meta.json");
    for _ in 0..300 {
        let meta: serde_json::Value = std::fs::read(&meta)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
        if let Some(latency) = meta["latency_ms"].as_u64() {
            assert!(latency >= 200, "{meta}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the recording never got its latency");
}

#[tokio::test]
async fn a_request_the_router_answers_itself_keeps_both_sizes() {
    let router = TestRouter::start(&config_with_backend("http://127.0.0.1:1", "")).await;
    let ghost = messages_body("ghost").to_string();
    for (sent, status) in [(ghost.as_str(), 404), ("no JSON at all", 400)] {
        let res = upload_slowly(&router, sent, Duration::ZERO).await;
        assert_eq!(res.status(), status);
        let id = request_id(&res);
        let answer = res.bytes().await.unwrap();
        let view = finished(&router, &id).await;
        assert_eq!(view.params.bytes, sent.len() as u64, "{sent}");
        assert_eq!(view.bytes, answer.len() as u64, "{sent}");
    }
}
