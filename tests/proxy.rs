mod support;

use std::time::{Duration, Instant};

use axum::body::Body;
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{Value, json};
use support::mock_upstream::{echo, json_response};
use support::router::{
    TOKEN, assert_images_refused, assert_thread_refused, config_with_backend, image_body,
    messages_body, model_ids, thread_body, tools_body,
};
use support::{MockUpstream, TestRouter};

#[tokio::test]
async fn health_needs_no_auth() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .http
        .get(router.url("/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["status"], "ok");
}

#[tokio::test]
async fn claude_codes_connection_warming_probe_is_answered_without_auth() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .http
        .head(router.url("/api/hello"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(res.bytes().await.unwrap().is_empty());
    let res = router
        .http
        .get(router.url("/api/hello"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404, "only the HEAD Claude Code sends");
}

#[tokio::test]
async fn rejects_missing_or_wrong_client_token() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router
        .http
        .get(router.url("/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "authentication_error");
    assert!(body["request_id"].is_string(), "{body}");

    let res = router
        .http
        .get(router.url("/v1/models"))
        .header("x-api-key", "wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    let res = router
        .http
        .get(router.url("/v1/models"))
        .header("authorization", format!("Bearer {TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "bearer form accepted");

    // Claude Code sends `x-api-key` for ANTHROPIC_API_KEY and the bearer for
    // ANTHROPIC_AUTH_TOKEN, so a shell with both variables set presents both
    // headers; one of them carrying the router token is enough.
    let res = router
        .http
        .get(router.url("/v1/models"))
        .header("x-api-key", "sk-ant-a-key-for-somewhere-else")
        .header("authorization", format!("Bearer {TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "either header may carry the token");

    assert!(
        upstream.received().is_empty(),
        "auth failures never reach a backend"
    );
}

#[tokio::test]
async fn lists_configured_models_in_order() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router.get("/v1/models").send().await.unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(model_ids(&body), ["fast", "smart"]);
    assert_eq!(body["data"][0]["display_name"], "Fast Mock");
    assert_eq!(body["data"][0]["type"], "model");
    assert_eq!(body["first_id"], "fast");
    assert_eq!(body["last_id"], "smart");
    assert_eq!(body["has_more"], false);

    let res = router.get("/v1/models/smart").send().await.unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["id"], "smart");

    let res = router.get("/v1/models/nope").send().await.unwrap();
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "not_found_error");
}

#[tokio::test]
async fn a_configured_models_window_is_listed_and_an_undeclared_one_is_not() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(
        &upstream.url(),
        "context_window = 262144\n",
    ))
    .await;

    let list: Value = router
        .get("/v1/models")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(model_ids(&list), ["fast", "smart"]);
    let fast = list["data"][0].as_object().unwrap();
    assert!(!fast.contains_key("context_window"), "{list}");
    assert!(!fast.contains_key("runtime"), "{list}");
    assert_eq!(list["data"][1]["context_window"], 262144);
    assert_eq!(list["data"][1]["runtime"]["max_input_tokens"], 262144);

    let one: Value = router
        .get("/v1/models/smart")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(one, list["data"][1], "one row, one shape");
}

#[tokio::test]
async fn drops_configured_fields_before_forwarding() {
    let upstream = MockUpstream::start(echo).await;
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"

[backends.vllm]
url = "{}"
drop_fields = ["context_management", "metadata.user_id"]

[[models]]
id = "fast"
backend = "vllm"
upstream_model = "mock-fast-v1"
"#,
        upstream.url()
    );
    let router = TestRouter::start(&config).await;
    let mut body = messages_body("fast");
    body["context_management"] = json!({"edits": [{"type": "clear_tool_uses_20250919"}]});

    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    assert_eq!(sent.get("context_management"), None);
    assert_eq!(
        sent["metadata"],
        json!({}),
        "only the listed key is removed"
    );
    assert_eq!(sent["model"], "mock-fast-v1");
    assert_eq!(sent["future_field"]["nested"], json!([1, 2, 3]));
    let keys: Vec<&String> = sent.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "model",
            "max_tokens",
            "messages",
            "metadata",
            "future_field"
        ],
        "order kept"
    );
}

#[tokio::test]
async fn a_backend_header_carries_what_the_client_sent_under_another_name() {
    let upstream = MockUpstream::start(echo).await;
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"

[backends.gateway]
url = "{}"
drop_headers = ["@claude-code"]

[backends.gateway.headers]
"x-session-id" = "cc-{{header:x-claude-code-session-id}}"
"x-client" = "anthroxy"

[[models]]
id = "fast"
backend = "gateway"
"#,
        upstream.url()
    );
    let router = TestRouter::start(&config).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .header("x-claude-code-session-id", "e96634a3-fa28")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let seen = upstream.last();
    assert_eq!(seen.header("x-session-id"), Some("cc-e96634a3-fa28"));
    assert_eq!(seen.header("x-client"), Some("anthroxy"));
    assert_eq!(seen.header("x-claude-code-session-id"), None);

    // No session header to read: the backend gets no half-filled value, and
    // not the client's own either.
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .header("x-session-id", "from-client")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let seen = upstream.last();
    assert_eq!(seen.header("x-session-id"), None);
    assert_eq!(seen.header("x-client"), Some("anthroxy"));
}

#[tokio::test]
async fn sets_configured_fields_in_the_body_the_backend_receives() {
    let upstream = MockUpstream::start(echo).await;
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"

[backends.gateway]
url = "{}"
drop_fields = ["metadata"]

[backends.gateway.set_fields]
"extraData.clientVersion" = "1.2.3"
"extraData.sessionId" = "cc-{{header:x-claude-code-session-id}}"
"metadata.user_id" = "gateway-user"
future_field.added = true

[[models]]
id = "fast"
backend = "gateway"
upstream_model = "mock-fast-v1"
"#,
        upstream.url()
    );
    let router = TestRouter::start(&config).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .header("x-claude-code-session-id", "e96634a3-fa28")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    assert_eq!(
        sent["extraData"],
        json!({"clientVersion": "1.2.3", "sessionId": "cc-e96634a3-fa28"})
    );
    assert_eq!(
        sent["metadata"],
        json!({"user_id": "gateway-user"}),
        "set after the drop, over what the client sent"
    );
    assert_eq!(sent["model"], "mock-fast-v1");
    assert_eq!(
        sent["future_field"],
        json!({"nested": [1, 2, 3], "added": true}),
        "an unquoted dotted key sets one field, beside what the client sent"
    );

    // `count_tokens` is a proxied body like any other.
    let res = router
        .post("/v1/messages/count_tokens", &messages_body("fast"))
        .header("x-claude-code-session-id", "e96634a3-fa28")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let seen = upstream.last();
    assert_eq!(seen.path_and_query, "/v1/messages/count_tokens");
    assert_eq!(seen.json()["extraData"]["sessionId"], "cc-e96634a3-fa28");

    // No session header to read: that one field is left out, the rest stay.
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        upstream.last().json()["extraData"],
        json!({"clientVersion": "1.2.3"})
    );
}

#[tokio::test]
async fn forwards_messages_with_rewritten_model_and_backend_credential() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .header(
            "anthropic-beta",
            "claude-code-20250219,interleaved-thinking-2025-05-14",
        )
        .header("user-agent", "claude-cli/2.1.0")
        .header("accept-encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    assert_eq!(res.headers()["x-anthroxy-model"], "fast");
    assert_eq!(res.headers()["x-anthroxy-upstream-model"], "mock-fast-v1");
    assert!(res.headers().contains_key("x-request-id"));
    assert_eq!(res.headers()["content-type"], "application/json");

    let seen = upstream.last();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path_and_query, "/v1/messages");
    let sent = seen.json();
    assert_eq!(
        sent["model"], "mock-fast-v1",
        "model rewritten to upstream name"
    );
    assert_eq!(
        sent["future_field"]["nested"],
        json!([1, 2, 3]),
        "unknown fields pass through"
    );
    assert_eq!(sent["metadata"]["user_id"], "u1");
    assert_eq!(
        seen.header("authorization"),
        Some("Bearer backend-secret-key")
    );
    assert_eq!(
        seen.header("x-api-key"),
        None,
        "client token never reaches the backend"
    );
    assert_eq!(seen.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(
        seen.header("anthropic-beta"),
        Some("claude-code-20250219,interleaved-thinking-2025-05-14,oauth-2025-04-20")
    );
    assert_eq!(seen.header("user-agent"), Some("claude-cli/2.1.0"));
    assert_eq!(seen.header("accept-encoding"), None);

    // Body relayed verbatim.
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["echo"]["body"]["model"], "mock-fast-v1");
}

#[tokio::test]
async fn model_named_by_alias_or_exact_id_is_not_rewritten_unnecessarily() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    // "smart" has no upstream_model: body is forwarded byte-for-byte.
    let raw = r#"{"model": "smart",   "max_tokens": 5, "messages": []}"#;
    let res = router
        .http
        .post(router.url("/v1/messages"))
        .header("x-api-key", TOKEN)
        .header("content-type", "application/json")
        .body(raw)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(std::str::from_utf8(&upstream.last().body).unwrap(), raw);

    // Alias resolves to the same route, model rewritten to the upstream name.
    let res = router
        .post("/v1/messages", &messages_body("claude-haiku-4-5"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.last().json()["model"], "mock-fast-v1");
    assert_eq!(res.headers()["x-anthroxy-model"], "fast");
}

#[tokio::test]
async fn unknown_model_is_404_listing_known_models() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router
        .post("/v1/messages", &messages_body("claude-opus-5"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "not_found_error");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("claude-opus-5") && message.contains("fast") && message.contains("smart"),
        "{message}"
    );
    assert!(upstream.received().is_empty());
}

#[tokio::test]
async fn a_model_id_that_is_not_utf8_is_404_in_the_router_shape() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router.get("/v1/models/%FF").send().await.unwrap();
    assert_eq!(res.status(), 404);
    assert_eq!(res.headers()["content-type"], "application/json");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "not_found_error");
    assert!(
        body["error"]["message"].as_str().unwrap().contains("%FF"),
        "{body}"
    );
    assert!(
        body["request_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("rtr_")),
        "{body}"
    );
}

#[tokio::test]
async fn unknown_model_uses_default_when_configured() {
    let upstream = MockUpstream::start(echo).await;
    let extra = "[routing]\ndefault_model = \"fast\"\n";
    let router = TestRouter::start(&config_with_backend(&upstream.url(), extra)).await;

    let res = router
        .post("/v1/messages", &messages_body("claude-opus-5"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["x-anthroxy-model"], "fast");
    assert_eq!(upstream.last().json()["model"], "mock-fast-v1");
}

#[tokio::test]
async fn count_tokens_is_routed_like_messages() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages/count_tokens", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.last().path_and_query, "/v1/messages/count_tokens");
}

#[tokio::test]
async fn query_string_is_preserved() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages?beta=true", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.last().path_and_query, "/v1/messages?beta=true");
}

#[tokio::test]
async fn malformed_body_is_400() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router
        .http
        .post(router.url("/v1/messages"))
        .header("x-api-key", TOKEN)
        .body("not json")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");

    let res = router
        .post("/v1/messages", &json!({"messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert!(body["error"]["message"].as_str().unwrap().contains("model"));

    // A JSON array also deserializes into the peek struct; the rewrite that
    // follows only handles an object.
    let res = router
        .post("/v1/messages", &json!(["fast", true]))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");

    // Nesting the router can skip but not rewrite: "fast" is renamed, so the
    // body has to be read in full.
    let deep = format!(
        "{{\"model\": \"fast\", \"x\": {}{}}}",
        "[".repeat(200),
        "]".repeat(200)
    );
    let res = router
        .http
        .post(router.url("/v1/messages"))
        .header("x-api-key", TOKEN)
        .header("content-type", "application/json")
        .body(deep)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "invalid_request_error");
}

/// The reason a body did not parse quotes the value that broke it, and that
/// value is as large as `server.max_body_bytes` allows.
#[tokio::test]
async fn a_body_that_will_not_parse_is_not_quoted_back_in_full() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router
        .post(
            "/v1/messages",
            &json!({"model": "fast", "stream": "x".repeat(5000)}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.len() < 300, "{} chars", message.len());
    assert!(message.contains("invalid type: string"), "{message}");
}

#[tokio::test]
async fn oversized_body_is_413() {
    let upstream = MockUpstream::start(echo).await;
    let config = config_with_backend(&upstream.url(), "")
        .replace("token = ", "max_body_bytes = 256\ntoken = ");
    let router = TestRouter::start(&config).await;
    let mut body = messages_body("fast");
    body["padding"] = Value::String("x".repeat(1024));
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 413);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "request_too_large");
}

#[tokio::test]
async fn unknown_path_is_404_in_anthropic_shape() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router.get("/v1/complete").send().await.unwrap();
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "not_found_error");

    // A method no route takes is answered in the same shape, not with the
    // empty body axum would send.
    let res = router.get("/v1/messages").send().await.unwrap();
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "not_found_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("GET /v1/messages"),
        "{body}"
    );
}

#[tokio::test]
async fn a_long_path_or_method_is_cut_before_it_is_echoed() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router
        .get(&format!("/v1/{}", "a".repeat(4096)))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.len() < 200 && message.contains('…'), "{message}");

    let res = router
        .http
        .request(
            reqwest::Method::from_bytes(&b"X".repeat(4096)).unwrap(),
            router.url("/v1/messages"),
        )
        .header("x-api-key", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 404);
    let body: Value = res.json().await.unwrap();
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.len() < 200 && message.contains('…'), "{message}");
}

#[tokio::test]
async fn streams_sse_chunks_as_they_arrive() {
    let upstream = MockUpstream::start(|_| {
        let events = futures_util::stream::iter(0..3).then(|i| async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            Ok::<_, std::io::Error>(format!("event: ping\ndata: {{\"n\":{i}}}\n\n"))
        });
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-cache")
            .body(Body::from_stream(events))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let mut body = messages_body("fast");
    body["stream"] = Value::Bool(true);
    let started = Instant::now();
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "text/event-stream");

    let mut stream = res.bytes_stream();
    let mut arrivals = Vec::new();
    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        arrivals.push(started.elapsed());
        text.push_str(std::str::from_utf8(&chunk.unwrap()).unwrap());
    }
    assert_eq!(text.matches("event: ping").count(), 3, "{text}");
    assert!(text.contains("data: {\"n\":2}"));
    let spread = *arrivals.last().unwrap() - arrivals[0];
    assert!(
        spread >= Duration::from_millis(200),
        "chunks were buffered: arrivals {arrivals:?}"
    );
}

/// A stop must not wait on a response that is still streaming: Claude Code
/// holds some open for minutes, and a service restart would wait with it.
/// What it cuts is cut before it returns, and recorded as cut by the stop,
/// not as a client that left.
#[tokio::test]
async fn a_stop_waits_for_a_stream_only_as_long_as_the_grace_period() {
    let upstream = MockUpstream::start(|_| {
        let events = futures_util::stream::iter(0..).then(|i| async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            Ok::<_, std::io::Error>(format!("event: ping\ndata: {{\"n\":{i}}}\n\n"))
        });
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(events))
            .unwrap()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let (bodies, stats) = (dir.path().join("bodies"), dir.path().join("stats"));
    let config = anthroxy::config::Config::parse(
        &config_with_backend(
            &upstream.url(),
            &format!(
                "\n[logging]\nbody_dir = {:?}\n[stats]\ndir = {:?}\n",
                bodies.display().to_string(),
                stats.display().to_string()
            ),
        ),
        anthroxy::config::process_env,
    )
    .unwrap();
    let server = anthroxy::server::Server::bind(&config).await.unwrap();
    let addr = server.local_addr();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let grace = Duration::from_millis(300);
    let serving = tokio::spawn(server.serve(
        async move {
            let _ = stopped.await;
        },
        grace,
    ));

    let mut body = messages_body("fast");
    body["stream"] = Value::Bool(true);
    let res = reqwest::Client::new()
        .post(format!("http://{addr}/v1/messages"))
        .header("x-api-key", TOKEN)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let mut stream = res.bytes_stream();
    stream.next().await.unwrap().unwrap();

    let stopping = Instant::now();
    stop.send(()).unwrap();
    let result = tokio::time::timeout(Duration::from_secs(3), serving).await;
    let elapsed = stopping.elapsed();
    result
        .expect("serve kept waiting on the open stream")
        .unwrap();
    assert!(elapsed >= grace, "the stream got no grace: {elapsed:?}");

    let entry = std::fs::read_dir(&bodies)
        .unwrap()
        .next()
        .expect("the request was recorded")
        .unwrap()
        .path();
    let meta: Value =
        serde_json::from_slice(&std::fs::read(entry.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["outcome"], "stopped", "{meta}");
    assert!(entry.join("response.sse").is_file());
    let lines = stats_lines(&stats);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["outcome"], "error", "{}", lines[0]);

    let rest = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(Ok(_)) = stream.next().await {}
    })
    .await;
    assert!(rest.is_ok(), "the client's stream was left open");
}

/// The token is checked only once a request head arrived, so a connection
/// that never finishes one must not hold a file descriptor for good: enough
/// of them and the router accepts nothing.
#[tokio::test]
async fn a_connection_that_sends_no_complete_request_head_is_closed() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let upstream = MockUpstream::start(echo).await;
    let config = anthroxy::config::Config::parse(
        &config_with_backend(&upstream.url(), "\n[stats]\nenabled = false\n"),
        anthroxy::config::process_env,
    )
    .unwrap();
    let server = anthroxy::server::Server::bind(&config)
        .await
        .unwrap()
        .with_head_timeout(Duration::from_millis(300));
    let addr = server.local_addr();
    tokio::spawn(server.serve(std::future::pending(), Duration::ZERO));

    let silent = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut partial = tokio::net::TcpStream::connect(addr).await.unwrap();
    partial
        .write_all(b"POST /v1/messages HTTP/1.1\r\nhost: x\r\n")
        .await
        .unwrap();
    for (name, mut stream) in [("silent", silent), ("partial", partial)] {
        let mut buf = Vec::new();
        let closed =
            tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut buf)).await;
        assert!(closed.is_ok(), "the {name} connection was left open");
    }

    let res = reqwest::Client::new()
        .get(format!("http://{addr}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "a prompt request is still served");
}

/// Connections are counted, so a crowd of idle sockets holds the router's
/// descriptors only up to the limit; the next one waits for a slot.
#[tokio::test]
async fn connections_past_the_limit_wait_for_a_slot() {
    let upstream = MockUpstream::start(echo).await;
    let config = anthroxy::config::Config::parse(
        &config_with_backend(&upstream.url(), "\n[stats]\nenabled = false\n"),
        anthroxy::config::process_env,
    )
    .unwrap();
    let server = anthroxy::server::Server::bind(&config)
        .await
        .unwrap()
        .with_max_connections(2);
    let addr = server.local_addr();
    tokio::spawn(server.serve(std::future::pending(), Duration::ZERO));

    let first = tokio::net::TcpStream::connect(addr).await.unwrap();
    let second = tokio::net::TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(700))
        .build()
        .unwrap();
    let held = client.get(format!("http://{addr}/healthz")).send().await;
    assert!(
        held.is_err(),
        "a third connection was served past the limit"
    );
    drop(first);
    let res = client
        .get(format!("http://{addr}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "a freed slot is taken");
    drop(second);
}

/// A body that arrives a byte at a time is not read for good: past the
/// deadline the request is answered 408 and the connection freed.
#[tokio::test]
async fn a_body_that_never_finishes_is_answered_408() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let upstream = MockUpstream::start(echo).await;
    let config = anthroxy::config::Config::parse(
        &config_with_backend(&upstream.url(), "\n[stats]\nenabled = false\n"),
        anthroxy::config::process_env,
    )
    .unwrap();
    let server = anthroxy::server::Server::bind(&config)
        .await
        .unwrap()
        .with_body_timeout(Duration::from_millis(300));
    let addr = server.local_addr();
    tokio::spawn(server.serve(std::future::pending(), Duration::ZERO));

    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            format!(
                "POST /v1/messages HTTP/1.1\r\nhost: x\r\nx-api-key: {TOKEN}\r\ncontent-type: application/json\r\ncontent-length: 1000\r\n\r\n{{\"model\":"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut buf = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut buf)).await;
    assert!(read.is_ok(), "the connection was left open");
    let text = String::from_utf8_lossy(&buf);
    assert!(text.starts_with("HTTP/1.1 408"), "{text}");
}

/// Every statistics line written under `dir`, parsed.
fn stats_lines(dir: &std::path::Path) -> Vec<Value> {
    std::fs::read_dir(dir)
        .unwrap()
        .flat_map(|file| {
            std::fs::read_to_string(file.unwrap().path())
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect::<Vec<Value>>()
        })
        .collect()
}

/// A request still waiting for the backend's headers when the grace period
/// ends is answered, not dropped: the client can tell to send it again. It is
/// recorded as cut by the stop.
#[tokio::test]
async fn a_stop_answers_a_request_still_waiting_for_its_backend_with_a_503() {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = format!("http://{}", silent.local_addr().unwrap());
    let held = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            sockets.push(socket);
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let (bodies, stats) = (dir.path().join("bodies"), dir.path().join("stats"));
    let config = anthroxy::config::Config::parse(
        &config_with_backend(
            &backend,
            &format!(
                "\n[logging]\nbody_dir = {:?}\n[stats]\ndir = {:?}\n",
                bodies.display().to_string(),
                stats.display().to_string()
            ),
        ),
        anthroxy::config::process_env,
    )
    .unwrap();
    let server = anthroxy::server::Server::bind(&config).await.unwrap();
    let addr = server.local_addr();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(server.serve(
        async move {
            let _ = stopped.await;
        },
        Duration::from_millis(100),
    ));

    let request = tokio::spawn(
        reqwest::Client::new()
            .post(format!("http://{addr}/v1/messages"))
            .header("x-api-key", TOKEN)
            .header("content-type", "application/json")
            .body(messages_body("fast").to_string())
            .send(),
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    stop.send(()).unwrap();

    let res = tokio::time::timeout(Duration::from_secs(3), request)
        .await
        .expect("the waiting request was answered")
        .unwrap()
        .unwrap();
    assert_eq!(res.status(), 503);
    let body: Value = res.json().await.unwrap();
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("stopping"),
        "{body}"
    );
    tokio::time::timeout(Duration::from_secs(3), serving)
        .await
        .expect("serve returned")
        .unwrap();
    held.abort();

    let entry = std::fs::read_dir(&bodies)
        .unwrap()
        .next()
        .expect("the request was recorded")
        .unwrap()
        .path();
    let meta: Value =
        serde_json::from_slice(&std::fs::read(entry.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["outcome"], "stopped", "{meta}");
    let lines = stats_lines(&stats);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["outcome"], "error", "{}", lines[0]);
    assert_eq!(lines[0]["status"], 503, "{}", lines[0]);
}

#[tokio::test]
async fn retries_connection_failures_then_reports_backend() {
    // Nothing listens here.
    let config = config_with_backend(
        "http://127.0.0.1:1",
        "[upstream]\nretries = 2\nretry_backoff = \"10ms\"\n",
    );
    let router = TestRouter::start(&config).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], "api_error");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("mock") && message.contains("3 attempt"),
        "{message}"
    );
    assert!(body["request_id"].is_string());
}

/// A backend that accepts connections, does `then` with each and never
/// answers.
async fn accepting<F>(then: impl Fn(tokio::net::TcpStream) -> F + Send + 'static) -> String
where
    F: Future<Output = ()> + Send + 'static,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(then(socket));
        }
    });
    addr.to_string()
}

/// Holds the connection open and never writes.
async fn silent(socket: tokio::net::TcpStream) {
    std::future::pending::<()>().await;
    drop(socket);
}

/// Reads what arrives first, then closes.
async fn hangs_up(mut socket: tokio::net::TcpStream) {
    let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut [0; 1024]).await;
}

/// ADR-0030: Claude Code shows the 502 at once instead of repeating it.
#[tokio::test]
async fn a_backend_that_cannot_be_connected_to_tells_the_client_not_to_retry() {
    for (case, url) in [
        ("refused", "http://127.0.0.1:1".to_owned()),
        ("unknown host", "http://backend.invalid".to_owned()),
        (
            "TLS handshake broken off",
            format!("https://{}", accepting(hangs_up).await),
        ),
        (
            "connect timeout",
            format!("https://{}", accepting(silent).await),
        ),
    ] {
        let config = config_with_backend(
            &url,
            "[upstream]\nretries = 1\nretry_backoff = \"5ms\"\nconnect_timeout = \"500ms\"\n",
        );
        let router = TestRouter::start(&config).await;
        for path in ["/v1/messages", "/v1/messages/count_tokens"] {
            let res = router
                .post(path, &messages_body("fast"))
                .send()
                .await
                .unwrap();
            assert_eq!(res.status(), 502, "{case}, {path}");
            assert!(
                res.headers()
                    .get("x-should-retry")
                    .is_some_and(|v| v == "false"),
                "{case}, {path}: {:?}",
                res.headers()
            );
            let body: Value = res.json().await.unwrap();
            let message = body["error"]["message"].as_str().unwrap();
            assert!(message.contains("unreachable"), "{case}, {path}: {message}");
        }
    }
}

#[tokio::test]
async fn a_backend_that_fails_once_connected_leaves_retrying_to_the_client() {
    let answers_502 = MockUpstream::start(|_| {
        json_response(
            502,
            json!({"type":"error","error":{"type":"api_error","message":"bad gateway"}}),
        )
    })
    .await;
    for (case, url) in [
        (
            "closed before answering",
            format!("http://{}", accepting(hangs_up).await),
        ),
        (
            "header timeout",
            format!("http://{}", accepting(silent).await),
        ),
        ("its own 502", answers_502.url()),
    ] {
        let config = config_with_backend(
            &url,
            "[upstream]\nretries = 0\nnon_stream_timeout = \"200ms\"\n",
        );
        let router = TestRouter::start(&config).await;
        let res = router
            .post("/v1/messages", &messages_body("fast"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 502, "{case}");
        assert!(res.headers().get("x-should-retry").is_none(), "{case}");
    }
}

/// The origin's model list is known, then nothing listens there any more.
#[tokio::test]
async fn an_unreachable_passthrough_backend_leaves_retrying_to_the_client() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let origin = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = socket.read(&mut [0; 4096]).await.unwrap();
        let list = r#"{"data":[{"id":"claude-opus-4-5","type":"model"}],"has_more":false}"#;
        let answer = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{list}",
            list.len()
        );
        socket.write_all(answer.as_bytes()).await.unwrap();
    });
    let config =
        passthrough_and_local(&url) + "\n[upstream]\nretries = 1\nretry_backoff = \"5ms\"\n";
    let router = TestRouter::start(&config).await;
    let subscription = "Bearer sk-ant-oat01-test";
    let listed = router
        .http
        .get(router.url("/v1/models"))
        .header("authorization", subscription)
        .send()
        .await
        .unwrap();
    let listed: Value = listed.json().await.unwrap();
    assert!(
        model_ids(&listed).contains(&"claude-opus-4-5".to_owned()),
        "{listed}"
    );
    origin.await.unwrap();

    let res = router
        .http
        .post(router.url("/v1/messages"))
        .header("authorization", subscription)
        .json(&messages_body("claude-opus-4-5"))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 502);
    assert!(res.headers().get("x-should-retry").is_none());
    let body: Value = res.json().await.unwrap();
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("unreachable"), "{message}");
}

#[tokio::test]
async fn refreshes_command_credential_on_401_and_retries_once() {
    let upstream = MockUpstream::start(|received| {
        if received.header("authorization") == Some("Bearer tok2") {
            echo(received)
        } else {
            json_response(401, json!({"type":"error","error":{"type":"authentication_error","message":"bad token"}}))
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
    assert_eq!(res.status(), 200);
    let seen = upstream.received();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].header("authorization"), Some("Bearer tok1"));
    assert_eq!(seen[1].header("authorization"), Some("Bearer tok2"));

    // Second request reuses the cached tok2: exactly one more upstream call.
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.received().len(), 3);
}

#[tokio::test]
async fn a_non_stream_body_that_never_arrives_trips_non_stream_timeout() {
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(200)
            .header("content-type", "application/json")
            .body(Body::from_stream(futures_util::stream::pending::<
                Result<bytes::Bytes, std::io::Error>,
            >()))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(
        &upstream.url(),
        "[upstream]\nnon_stream_timeout = \"150ms\"\n",
    ))
    .await;
    let started = Instant::now();
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    let body: Value = res.json().await.unwrap();
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains("non_stream_timeout"), "{message}");
}

const MESSAGE_START: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"mock\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n";
const TEXT_BLOCK_START: &str = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n";
const TEXT_DELTA: &str = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n";
const PING: &str = "event: ping\ndata: {\"type\": \"ping\"}\n\n";
const COMMENT: &str = ": keep-alive\n\n";

/// Streams `events` through the router, each after its delay in
/// milliseconds, then stays silent when `hang` is set. Returns what the
/// client read, whether the body broke off, and how long it took.
async fn stream_events(
    upstream_config: &str,
    events: &'static [(u64, &'static str)],
    hang: bool,
) -> (String, bool, Duration) {
    let upstream = MockUpstream::start(move |_| {
        let sent = futures_util::stream::iter(events).then(|(delay, event)| async move {
            tokio::time::sleep(Duration::from_millis(*delay)).await;
            Ok::<_, std::io::Error>(bytes::Bytes::from_static(event.as_bytes()))
        });
        let body = if hang {
            Body::from_stream(sent.chain(futures_util::stream::pending()))
        } else {
            Body::from_stream(sent)
        };
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(body)
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(
        &upstream.url(),
        &format!("[upstream]\n{upstream_config}\n"),
    ))
    .await;
    let mut body = messages_body("fast");
    body["stream"] = Value::Bool(true);
    let started = Instant::now();
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let mut stream = res.bytes_stream();
    let mut read = String::new();
    let mut broke = false;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(chunk) => read.push_str(std::str::from_utf8(&chunk).unwrap()),
            Err(_) => {
                broke = true;
                break;
            }
        }
    }
    (read, broke, started.elapsed())
}

#[tokio::test]
async fn an_opened_stream_waits_for_content_under_the_first_byte_timeout() {
    let (read, broke, _) = stream_events(
        "stream_first_byte_timeout = \"5s\"\nstream_idle_timeout = \"150ms\"",
        &[
            (0, MESSAGE_START),
            (0, TEXT_BLOCK_START),
            (0, PING),
            (600, TEXT_DELTA),
        ],
        false,
    )
    .await;
    assert!(!broke, "cut after: {read}");
    assert!(read.contains("text_delta"), "{read}");
}

#[tokio::test]
async fn an_opened_stream_that_stays_silent_trips_the_first_byte_timeout() {
    let (read, broke, elapsed) = stream_events(
        "stream_first_byte_timeout = \"400ms\"\nstream_idle_timeout = \"50ms\"",
        &[(0, MESSAGE_START)],
        true,
    )
    .await;
    assert!(broke, "{read}");
    assert!(elapsed >= Duration::from_millis(400), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[tokio::test]
async fn keep_alives_before_content_restart_the_first_byte_timeout() {
    let (read, broke, elapsed) = stream_events(
        "stream_first_byte_timeout = \"500ms\"\nstream_idle_timeout = \"50ms\"",
        &[
            (0, MESSAGE_START),
            (250, COMMENT),
            (250, PING),
            (250, COMMENT),
            (250, TEXT_DELTA),
        ],
        false,
    )
    .await;
    assert!(!broke, "cut after {elapsed:?}: {read}");
    assert!(read.contains("text_delta"), "{read}");
}

#[tokio::test]
async fn a_stream_silent_after_content_trips_the_idle_timeout() {
    let (read, broke, elapsed) = stream_events(
        "stream_first_byte_timeout = \"30s\"\nstream_idle_timeout = \"150ms\"",
        &[(0, MESSAGE_START), (0, TEXT_BLOCK_START), (0, TEXT_DELTA)],
        true,
    )
    .await;
    assert!(broke, "{read}");
    assert!(read.contains("text_delta"), "{read}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[tokio::test]
async fn keep_alives_after_content_restart_the_idle_timeout() {
    let (read, broke, elapsed) = stream_events(
        "stream_first_byte_timeout = \"30s\"\nstream_idle_timeout = \"500ms\"",
        &[
            (0, MESSAGE_START),
            (0, TEXT_DELTA),
            (250, COMMENT),
            (250, PING),
            (250, COMMENT),
            (250, TEXT_DELTA),
        ],
        false,
    )
    .await;
    assert!(!broke, "cut after {elapsed:?}: {read}");
    assert_eq!(read.matches("text_delta").count(), 2, "{read}");
}

fn passthrough_and_local(url: &str) -> String {
    format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"
v1_auth = "none"

[backends.account]
kind = "passthrough"
url = "{url}"

[backends.mock]
url = "{url}"
credential = {{ kind = "static", value = "backend-secret-key" }}

[[models]]
id = "fast"
backend = "mock"
upstream_model = "mock-fast-v1"
"#
    )
}

/// A passthrough origin's model list, holding `claude-opus-4-5` alone.
fn opus_list() -> Response {
    json_response(
        200,
        json!({
            "data": [{
                "id": "claude-opus-4-5",
                "type": "model",
                "display_name": "Opus",
                "created_at": "2024-01-01T00:00:00Z"
            }],
            "has_more": false
        }),
    )
}

#[tokio::test]
async fn v1_auth_none_serves_v1_without_a_router_token() {
    let upstream = MockUpstream::start(|req| {
        if req.path_and_query.starts_with("/v1/models") {
            json_response(
                200,
                json!({
                    "data": [{
                        "id": "claude-opus-4-5",
                        "type": "model",
                        "display_name": "Opus",
                        "created_at": "2024-01-01T00:00:00Z"
                    }, {
                        "id": "fast",
                        "type": "model",
                        "display_name": "Should lose",
                        "created_at": "2024-01-01T00:00:00Z"
                    }],
                    "has_more": false
                }),
            )
        } else {
            echo(req)
        }
    })
    .await;
    let router = TestRouter::start(&passthrough_and_local(&upstream.url())).await;

    let res = router
        .http
        .get(router.url("/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(model_ids(&body), ["claude-opus-4-5", "fast"]);

    let res = router
        .http
        .post(router.url("/v1/messages"))
        .header("authorization", "Bearer sk-ant-oat01-test")
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .body(messages_body("claude-opus-4-5").to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let seen = upstream.received();
    let messages = seen
        .iter()
        .find(|r| r.path_and_query.starts_with("/v1/messages"))
        .expect("messages reached upstream");
    assert_eq!(
        messages.header("authorization"),
        Some("Bearer sk-ant-oat01-test")
    );
    assert!(messages.header("x-anthroxy-backend").is_none());

    let res = router
        .http
        .post(router.url("/v1/messages"))
        .header("anthropic-version", "2023-06-01")
        .header("content-type", "application/json")
        .body(messages_body("fast").to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let seen = upstream.received();
    let messages: Vec<_> = seen
        .iter()
        .filter(|r| r.path_and_query.starts_with("/v1/messages"))
        .collect();
    assert_eq!(messages.len(), 2, "{seen:?}");
    let local = messages
        .iter()
        .find(|r| r.json()["model"] == "mock-fast-v1")
        .expect("local model rewritten");
    assert_eq!(
        local.header("authorization"),
        Some("Bearer backend-secret-key")
    );

    let res = router
        .http
        .get(router.url("/api/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
}

#[tokio::test]
async fn a_credential_refresh_does_not_spend_the_retry_budget() {
    // 401 once, then the retryable status for as many attempts as the budget
    // allows; the refresh re-send must not be one of them.
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    let upstream = MockUpstream::start(move |received| {
        match seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) {
            0 => json_response(
                401,
                json!({"type":"error","error":{"type":"authentication_error","message":"stale"}}),
            ),
            1 | 2 => json_response(
                429,
                json!({"type":"error","error":{"type":"rate_limit_error","message":"slow down"}}),
            ),
            _ => echo(received),
        }
    })
    .await;
    let config = config_with_backend(
        &upstream.url(),
        "[upstream]\nretries = 2\nretry_backoff = \"1ms\"\nretry_on_status = [429]\n",
    )
    .replace(
        r#"credential = { kind = "static", value = "backend-secret-key" }"#,
        r#"credential = { kind = "command", command = "echo tok" }"#,
    );
    let router = TestRouter::start(&config).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        upstream.received().len(),
        4,
        "401 re-send, then both retries"
    );
}

#[tokio::test]
async fn static_credential_is_not_retried_on_401() {
    let upstream = MockUpstream::start(|_| {
        json_response(
            401,
            json!({"type":"error","error":{"type":"authentication_error","message":"bad token"}}),
        )
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    assert_eq!(upstream.received().len(), 1);
}

#[tokio::test]
async fn upstream_error_body_is_relayed_unchanged() {
    // Claude Code drops `output_config.effort` and retries only when the
    // message starts with these words.
    const BODY: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Unexpected value(s) `effort` for the `output_config` parameter"}}"#;
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(400)
            .header("content-type", "application/json")
            .body(Body::from(BODY))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(res.headers()["content-type"], "application/json");
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    assert!(res.headers().contains_key("x-request-id"));
    assert_eq!(res.text().await.unwrap(), BODY);
}

/// vLLM's Messages endpoint refusing a prompt over the context window.
const VLLM_OVERFLOW: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"This model's maximum context length is 8192 tokens. However, your prompt contains 9000 input tokens, which exceeds this limit even without any output tokens. Please reduce the length of the input prompt."}}"#;

/// vLLM's Messages endpoint serving a model without a vision tower.
const VLLM_NO_IMAGES: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"mock-fast-v1 is not a multimodal model"}}"#;

/// The message of the `invalid_request_error` document `res` carries.
async fn error_message(res: reqwest::Response) -> String {
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["type"], "error", "{body}");
    assert_eq!(body["error"]["type"], "invalid_request_error", "{body}");
    body["error"]["message"].as_str().unwrap().to_owned()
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
async fn an_anthropic_backends_overflow_reaches_the_client_with_its_sizes() {
    let upstream = refusing(400, VLLM_OVERFLOW).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let words = serde_json::from_str::<Value>(VLLM_OVERFLOW).unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        error_message(res).await,
        format!("prompt is too long: 9000 tokens > 8192 maximum ({words})")
    );
}

#[tokio::test]
async fn an_anthropic_backends_output_overflow_asks_for_a_smaller_max_tokens() {
    const OUTPUT_OVERFLOW: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"This model's maximum context length is 8192 tokens. However, you requested 9000 tokens (7000 in the messages, 2000 in the completion). Please reduce the length of the messages or completion."}}"#;
    let upstream = refusing(400, OUTPUT_OVERFLOW).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let message = error_message(res).await;
    assert!(
        message.starts_with(
            "input length and `max_tokens` exceed context limit: 7000 + 2000 > 8192 (This model's"
        ),
        "{message}"
    );
}

#[tokio::test]
async fn an_anthropic_backends_overflow_is_a_400_whatever_status_it_came_with() {
    const WITH_MORE: &str = r#"{"type":"error","error":{"param":"messages","type":"invalid_request_error","message":"This model's maximum context length is 8192 tokens. However, your prompt contains 9000 input tokens, which exceeds this limit even without any output tokens. Please reduce the length of the input prompt."},"request_id":"req_up"}"#;
    for status in [500, 503] {
        let upstream = MockUpstream::start(move |_| {
            Response::builder()
                .status(status)
                .header("content-type", "application/json; charset=utf-8")
                .body(Body::from(WITH_MORE))
                .unwrap()
        })
        .await;
        let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
        let res = router
            .post("/v1/messages", &messages_body("fast"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 400, "{status}");
        assert_eq!(
            res.headers()["content-type"],
            "application/json; charset=utf-8",
            "a reworded document keeps the backend's content-type"
        );
        assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
        let mut expected: Value = serde_json::from_str(WITH_MORE).unwrap();
        let words = expected["error"]["message"].as_str().unwrap().to_owned();
        expected["error"]["message"] = Value::String(format!(
            "prompt is too long: 9000 tokens > 8192 maximum ({words})"
        ));
        assert_eq!(
            res.text().await.unwrap(),
            serde_json::to_string(&expected).unwrap(),
            "only the message changes"
        );
    }
}

#[tokio::test]
async fn an_anthropic_backends_overflow_that_needs_no_rewording_is_a_400_as_it_came() {
    const WORDED: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 9000 tokens > 8192 maximum (This model's maximum context length is 8192 tokens.)"}}"#;
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(500)
            .header("content-type", "application/json; charset=utf-8")
            .header("x-should-retry", "true")
            .body(Body::from(WORDED))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(
        res.headers()["content-type"],
        "application/json; charset=utf-8"
    );
    assert_eq!(res.headers().get_all("x-should-retry").iter().count(), 1);
    assert_eq!(res.headers()["x-should-retry"], "false");
    assert_eq!(res.text().await.unwrap(), WORDED);
}

#[tokio::test]
async fn an_anthropic_backends_overflow_it_cannot_reword_is_a_400_as_it_came() {
    const LLAMA: &str = r#"{"error":{"code":500,"type":"exceed_context_size_error","message":"request (9000 tokens) exceeds the available context size (8192 tokens), try increasing it"}}"#;
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(500)
            .header("content-type", "application/json; charset=utf-8")
            .header("x-should-retry", "true")
            .body(Body::from(LLAMA))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(
        res.headers()["content-type"],
        "application/json; charset=utf-8"
    );
    assert_eq!(res.headers().get_all("x-should-retry").iter().count(), 1);
    assert_eq!(res.headers()["x-should-retry"], "false");
    assert_eq!(res.text().await.unwrap(), LLAMA);
}

#[tokio::test]
async fn an_anthropic_backends_overflow_tells_the_client_not_to_retry() {
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(500)
            .header("content-type", "application/json")
            .header("x-should-retry", "true")
            .header("retry-after", "7")
            .header("x-trace", "t-1")
            .body(Body::from(VLLM_OVERFLOW))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    assert_eq!(
        res.headers().get_all("x-should-retry").iter().count(),
        1,
        "replaced, not added"
    );
    assert_eq!(res.headers()["x-should-retry"], "false");
    assert_eq!(res.headers()["retry-after"], "7");
    assert_eq!(res.headers()["x-trace"], "t-1");
}

#[tokio::test]
async fn an_anthropic_backends_body_that_is_no_error_document_keeps_its_status() {
    const TEXT: &str = "This model's maximum context length is 8192 tokens.";
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(500)
            .header("content-type", "text/plain")
            .header("x-should-retry", "true")
            .body(Body::from(TEXT))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 500);
    assert_eq!(res.headers()["x-should-retry"], "true");
    assert_eq!(res.text().await.unwrap(), TEXT);
}

#[tokio::test]
async fn a_passthrough_backends_refusal_keeps_its_status_and_bytes() {
    for (status, words) in [
        (400, VLLM_OVERFLOW),
        (500, VLLM_OVERFLOW),
        (500, VLLM_NO_IMAGES),
    ] {
        let upstream = MockUpstream::start(move |req| {
            if req.path_and_query.starts_with("/v1/models") {
                opus_list()
            } else {
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .header("x-should-retry", "true")
                    .body(Body::from(words))
                    .unwrap()
            }
        })
        .await;
        let router = TestRouter::start(&passthrough_and_local(&upstream.url())).await;
        let res = router
            .http
            .post(router.url("/v1/messages"))
            .header("authorization", "Bearer sk-ant-oat01-test")
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .body(image_body("claude-opus-4-5").to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), status);
        assert!(res.headers().get("x-anthroxy-backend").is_none());
        assert_eq!(res.headers()["x-should-retry"], "true");
        assert_eq!(res.text().await.unwrap(), words);
    }
}

#[tokio::test]
async fn non_json_upstream_error_passes_through_verbatim() {
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(503)
            .header("content-type", "text/plain")
            .body(Body::from("backend down"))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 503);
    assert_eq!(res.headers()["content-type"], "text/plain");
    assert_eq!(res.text().await.unwrap(), "backend down");
}

#[tokio::test]
async fn upstream_error_body_that_breaks_off_is_a_502() {
    // Headers and a first chunk go out, then the body breaks off.
    let upstream = MockUpstream::start(|_| {
        let chunks = futures_util::stream::iter(0..2).then(|i| async move {
            tokio::time::sleep(Duration::from_millis(50 * i)).await;
            if i == 0 {
                Ok("partial")
            } else {
                Err(std::io::Error::other("connection reset"))
            }
        });
        Response::builder()
            .status(500)
            .header("content-type", "text/plain")
            .body(Body::from_stream(chunks))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502, "the backend failed, not the client");
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "api_error");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("mock") && message.contains("body"),
        "{message}"
    );
}

/// Error bodies are read whole; one that never ends must not grow the
/// router's memory until the read timeout.
#[tokio::test]
async fn an_upstream_error_body_without_end_is_cut_off_with_a_502() {
    let upstream = MockUpstream::start(|_| {
        let chunks = futures_util::stream::repeat_with(|| {
            Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![b'x'; 64 * 1024]))
        });
        Response::builder()
            .status(500)
            .header("content-type", "text/plain")
            .body(Body::from_stream(chunks))
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .expect("the router answered before the client gave up");
    assert_eq!(res.status(), 502);
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    let body: Value = res.json().await.unwrap();
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("mock") && message.contains("bytes"),
        "{message}"
    );
}

/// The router refuses to follow a redirect, so it must not hand one to the
/// client either: Claude Code would follow it, with the conversation and the
/// router token, to an address the configuration never named.
#[tokio::test]
async fn a_backend_redirect_is_not_passed_on_to_the_client() {
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(302)
            .header("location", "http://127.0.0.1:1/v1/messages")
            .body(Body::empty())
            .unwrap()
    })
    .await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["type"], "api_error");
    let message = body["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("mock") && message.contains("302") && message.contains("127.0.0.1:1"),
        "{message}"
    );
}

#[tokio::test]
async fn retries_configured_statuses() {
    let upstream = MockUpstream::start({
        let calls = std::sync::atomic::AtomicUsize::new(0);
        move |received| {
            if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                json_response(
                    503,
                    json!({"type":"error","error":{"type":"api_error","message":"warming up"}}),
                )
            } else {
                echo(received)
            }
        }
    })
    .await;
    let config = config_with_backend(
        &upstream.url(),
        "[upstream]\nretries = 1\nretry_backoff = \"5ms\"\nretry_on_status = [503]\n",
    );
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.received().len(), 2);
}

#[tokio::test]
async fn custom_credential_header_reaches_the_backend() {
    let upstream = MockUpstream::start(echo).await;
    let config = config_with_backend(&upstream.url(), "").replace(
        r#"credential = { kind = "static", value = "backend-secret-key" }"#,
        r#"credential = { kind = "static", value = "backend-secret-key", header = { name = "api-key" } }"#,
    );
    let router = TestRouter::start(&config).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let seen = upstream.last();
    assert_eq!(seen.header("api-key"), Some("backend-secret-key"));
    assert_eq!(seen.header("authorization"), None);
    assert_eq!(seen.header("x-api-key"), None);
}

#[tokio::test]
async fn unsigned_thinking_blocks_are_removed_before_an_anthropic_backend() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let mut body = messages_body("smart");
    body["messages"] = json!([
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "from a local model"},
            {"type": "text", "text": "hello"}
        ]},
        {"role": "user", "content": "go on"}
    ]);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    assert_eq!(
        sent["messages"][1]["content"],
        json!([{"type": "text", "text": "hello"}])
    );
    assert_eq!(
        sent["future_field"],
        json!({"nested": [1, 2, 3]}),
        "the rest is intact"
    );

    // A signed block is the backend's own and is relayed byte for byte.
    body["messages"][1]["content"][0]["signature"] = json!("sig");
    let raw = body.to_string();
    let res = router
        .post("/v1/messages", &body)
        .body(raw.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.last().body, raw.as_bytes(), "untouched bytes");
}

/// ADR-0013: vLLM names a Kimi model's tool calls `functions.<name>:<n>`,
/// which the Anthropic API rejects in the history of a switched session.
#[tokio::test]
async fn tool_call_ids_an_anthropic_backend_rejects_are_rewritten() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let mut body = messages_body("smart");
    body["messages"] = json!([
        {"role": "user", "content": "run it"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "functions.Bash:0", "name": "Bash", "input": {"command": "ls"}}
        ]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "functions.Bash:0", "content": "a.txt"}
        ]}
    ]);
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    let sent = upstream.last().json();
    assert_eq!(sent["messages"][1]["content"][0]["id"], "functions_Bash_0");
    assert_eq!(
        sent["messages"][2]["content"][0]["tool_use_id"],
        "functions_Bash_0"
    );
    assert_eq!(sent["future_field"], json!({"nested": [1, 2, 3]}));
}

/// A backend entry that names a proxy is reached through it; the backend
/// beside it still connects directly.
#[tokio::test]
async fn a_backend_with_a_proxy_is_reached_through_it() {
    let direct = MockUpstream::start(echo).await;
    let proxy = MockUpstream::start(echo).await;
    // Nothing listens there, so only the proxy can deliver the request.
    let extra = format!(
        r#"
[[models]]
id = "far"
backend = "far"

[backends.far]
url = "http://127.0.0.1:1"
proxy = "http://alice:p%40ss@{}"
"#,
        proxy.addr
    );
    let router = TestRouter::start(&config_with_backend(&direct.url(), &extra)).await;

    for model in ["far", "fast"] {
        let res = router
            .post("/v1/messages", &messages_body(model))
            .send()
            .await
            .unwrap();
        let status = res.status();
        let body = res.text().await.unwrap();
        assert_eq!(status, 200, "{model}: {body}");
    }
    let seen = proxy.received();
    assert_eq!(
        seen.len(),
        1,
        "only the backend that names the proxy uses it"
    );
    assert_eq!(seen[0].path_and_query, "/v1/messages");
    assert_eq!(seen[0].header("host"), Some("127.0.0.1:1"));
    assert_eq!(
        seen[0].header("proxy-authorization"),
        Some("Basic YWxpY2U6cEBzcw==")
    );
    assert_eq!(direct.received().len(), 1);
    assert_eq!(direct.last().header("proxy-authorization"), None);
}

#[tokio::test]
async fn passthrough_exposes_openai_shaped_model_identity() {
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
                        "owned_by": "xai"
                    }]
                }),
            )
        } else {
            echo(req)
        }
    })
    .await;
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"
v1_auth = "none"

[backends.account]
kind = "passthrough"
url = "{url}"
"#,
        url = upstream.url()
    );
    let router = TestRouter::start(&config).await;
    let res = router
        .http
        .get(router.url("/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(model_ids(&body), ["grok-4"]);
    assert_eq!(body["data"][0]["type"], "model");
    assert_eq!(body["data"][0]["display_name"], "grok-4");
    assert!(
        body["data"][0]["created_at"]
            .as_str()
            .unwrap()
            .starts_with("2023"),
        "{}",
        body["data"][0]["created_at"]
    );
}

/// A `header_command` table for the mock backend running `script`, written to
/// a file in `dir`.
fn header_command(dir: &std::path::Path, script: &str) -> String {
    let path = dir.join("headers.sh");
    std::fs::write(&path, script).unwrap();
    format!(
        "[backends.mock.header_command]\ncommand = \"sh {}\"\n[backends.mock.header_command.env]\nGW_SESSION = \"cc-{{header:x-claude-code-session-id}}\"\n",
        path.display()
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[tokio::test]
async fn a_header_command_sets_headers_on_each_attempt_from_what_it_is_told() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    let upstream = MockUpstream::start(move |received| {
        if seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            json_response(
                503,
                json!({"type":"error","error":{"type":"overloaded_error","message":"busy"}}),
            )
        } else {
            echo(received)
        }
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let script = r#"printf '{"x-gw-attempt":"%s","x-gw-backend":"%s","x-gw-method":"%s","x-gw-path":"%s","x-gw-url":"%s","x-gw-model":"%s","x-gw-sha":"%s","x-gw-request-id":"%s","x-gw-session":"%s","x-over":"cmd"}' "$ANTHROXY_ATTEMPT" "$ANTHROXY_BACKEND" "$ANTHROXY_METHOD" "$ANTHROXY_PATH" "$ANTHROXY_URL" "$ANTHROXY_MODEL" "$ANTHROXY_BODY_SHA256" "$ANTHROXY_REQUEST_ID" "$GW_SESSION""#;
    let config = config_with_backend(
        &upstream.url(),
        &format!(
            "[upstream]\nretries = 1\nretry_backoff = \"1ms\"\nretry_on_status = [503]\n[backends.mock.headers]\nx-over = \"static\"\n{}",
            header_command(dir.path(), script)
        ),
    );
    let router = TestRouter::start(&config).await;

    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .header("x-claude-code-session-id", "s-1")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let request_id = res.headers()["x-request-id"].to_str().unwrap().to_owned();
    let seen = upstream.received();
    assert_eq!(seen.len(), 2);
    for (number, received) in seen.iter().enumerate() {
        let attempt = (number + 1).to_string();
        assert_eq!(received.header("x-gw-attempt"), Some(attempt.as_str()));
        assert_eq!(received.header("x-gw-backend"), Some("mock"));
        assert_eq!(received.header("x-gw-method"), Some("POST"));
        assert_eq!(received.header("x-gw-path"), Some("/v1/messages"));
        assert_eq!(
            received.header("x-gw-url"),
            Some(format!("{}/v1/messages", upstream.url()).as_str())
        );
        assert_eq!(received.header("x-gw-model"), Some("mock-fast-v1"));
        assert_eq!(
            received.header("x-gw-sha"),
            Some(sha256_hex(&received.body).as_str())
        );
        assert_eq!(
            received.header("x-gw-request-id"),
            Some(request_id.as_str())
        );
        assert_eq!(received.header("x-gw-session"), Some("cc-s-1"));
        assert_eq!(received.header("x-over"), Some("cmd"), "beats `headers`");
        assert_eq!(
            received.header("authorization"),
            Some("Bearer backend-secret-key")
        );
    }
}

#[tokio::test]
async fn a_header_command_env_value_whose_header_is_missing_is_not_set() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let script = r#"printf '{"x-gw-session":"%s"}' "${GW_SESSION-unset}""#;
    let config = config_with_backend(&upstream.url(), &header_command(dir.path(), script));
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.last().header("x-gw-session"), Some("unset"));
}

#[tokio::test]
async fn a_failed_header_command_answers_502_and_sends_nothing() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    for (script, cause) in [
        (
            "echo 'no key' >&2; exit 3",
            "header command failed: exit 3: no key",
        ),
        (
            r#"printf '{"authorization":"Bearer mine"}'"#,
            "header command failed: `authorization` is the backend credential's header",
        ),
        (
            "printf 'x-a: 1'",
            "header command failed: stdout is not JSON",
        ),
    ] {
        let config = config_with_backend(&upstream.url(), &header_command(dir.path(), script));
        let router = TestRouter::start(&config).await;
        let res = router
            .post("/v1/messages", &messages_body("fast"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 502, "{script}");
        assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
        let body: Value = res.json().await.unwrap();
        let message = body["error"]["message"].as_str().unwrap();
        assert!(
            message.starts_with(&format!("backend `mock`: {cause}")),
            "{message}"
        );
    }
    assert!(upstream.received().is_empty());
}

#[tokio::test]
async fn a_header_command_runs_for_the_requests_the_router_makes_itself() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let script = r#"printf '{"x-gw-path":"%s","x-gw-request-id":"%s","x-gw-model":"%s"}' "$ANTHROXY_PATH" "$ANTHROXY_REQUEST_ID" "$ANTHROXY_MODEL""#;
    let config = config_with_backend(&upstream.url(), &header_command(dir.path(), script)).replace(
        "anthropic_beta = [",
        "live_models = true\nanthropic_beta = [",
    );
    let router = TestRouter::start(&config).await;
    let res = router.get("/v1/models").send().await.unwrap();
    assert_eq!(res.status(), 200);
    let pull = upstream.last();
    assert_eq!(pull.path_and_query, "/v1/models");
    assert_eq!(pull.header("x-gw-path"), Some("/v1/models"));
    assert_eq!(pull.header("x-gw-request-id"), Some(""));
    assert_eq!(pull.header("x-gw-model"), Some(""));
}

#[tokio::test]
async fn a_header_command_is_not_told_the_userinfo_of_the_backend_url() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let script = r#"printf '{"x-gw-url":"%s"}' "$ANTHROXY_URL""#;
    let with_userinfo = upstream.url().replace("http://", "http://user:pw@");
    let config = config_with_backend(&with_userinfo, &header_command(dir.path(), script));
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        upstream.last().header("x-gw-url"),
        Some(format!("{}/v1/messages", upstream.url()).as_str())
    );
}

#[tokio::test]
async fn an_anthropic_backend_is_not_sent_the_tools_its_model_drops() {
    let upstream = MockUpstream::start(echo).await;
    let config = config_with_backend(
        &upstream.url(),
        "drop_tools = [\"mcp__browser__*\", \"Workflow\"]",
    );
    let router = TestRouter::start(&config).await;
    let mut expected = tools_body("smart");
    expected["tools"].as_array_mut().unwrap().truncate(1);
    expected["messages"][1]["content"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        let res = router
            .post(path, &tools_body("smart"))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{path}");
        assert_eq!(upstream.last().json(), expected, "{path}");
    }

    let other = tools_body("fast");
    let res = router.post("/v1/messages", &other).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(
        upstream.last().json()["tools"],
        other["tools"],
        "the key belongs to one model"
    );
}

#[tokio::test]
async fn a_request_without_the_dropped_tools_reaches_the_backend_as_sent() {
    let upstream = MockUpstream::start(echo).await;
    let config = config_with_backend(&upstream.url(), "drop_tools = [\"mcp__other__*\"]");
    let router = TestRouter::start(&config).await;
    // The space after `{` does not survive a rewrite.
    let body = tools_body("smart").to_string().replacen('{', "{ ", 1);
    let res = router
        .post("/v1/messages", &Value::Null)
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.last().body, body);
}

#[tokio::test]
async fn an_image_for_a_model_that_takes_none_is_refused_without_the_backend() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "images = false")).await;
    assert_images_refused(&router, &image_body("smart"), "declared").await;
    assert!(upstream.received().is_empty());
}

#[tokio::test]
async fn only_a_messages_request_with_an_image_for_that_model_is_refused() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "images = false")).await;
    for (path, body) in [
        ("/v1/messages", messages_body("smart")),
        ("/v1/messages", image_body("fast")),
        ("/v1/messages/count_tokens", image_body("smart")),
    ] {
        let sent = upstream.received().len();
        let res = router.post(path, &body).send().await.unwrap();
        assert_eq!(res.status(), 200, "{path} {}", body["model"]);
        assert_eq!(upstream.received().len(), sent + 1);
    }
}

#[tokio::test]
async fn an_anthropic_backends_refusal_of_images_is_worded_for_the_client() {
    for status in [400, 500] {
        let upstream = refusing(status, VLLM_NO_IMAGES).await;
        let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
        let case = format!("HTTP {status}");
        assert_images_refused(&router, &image_body("fast"), &case).await;
    }
}

#[tokio::test]
async fn a_threaded_request_for_a_model_the_router_serves_is_refused_without_the_backend() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        assert_thread_refused(router.post(path, &thread_body("fast")), "fast", path).await;
    }
    assert!(upstream.received().is_empty());
}

#[tokio::test]
async fn a_long_model_name_does_not_reach_the_refusal_of_a_thread_in_full() {
    let upstream = MockUpstream::start(echo).await;
    let config = config_with_backend(&upstream.url(), "[routing]\ndefault_model = \"fast\"\n");
    let router = TestRouter::start(&config).await;
    let body = thread_body(&"m".repeat(4096));
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 400);
    let text = res.text().await.unwrap();
    assert!(text.len() < 400, "{text}");
}

#[tokio::test]
async fn a_null_thread_is_none_and_reaches_the_backend_as_sent() {
    let upstream = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&upstream.url(), "")).await;
    let mut body = messages_body("fast");
    body["thread"] = Value::Null;
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.last().json().get("thread"), Some(&Value::Null));
}

#[tokio::test]
async fn a_passthrough_backend_receives_a_thread_as_sent() {
    let upstream = MockUpstream::start(|req| {
        if req.path_and_query.starts_with("/v1/models") {
            opus_list()
        } else {
            echo(req)
        }
    })
    .await;
    let router = TestRouter::start(&passthrough_and_local(&upstream.url())).await;
    let body = thread_body("claude-opus-4-5");
    let res = router.post("/v1/messages", &body).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(upstream.last().json(), body);
}
