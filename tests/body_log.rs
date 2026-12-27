mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use anthroxy::activity::{ExchangeView, Outcome};
use anthroxy::config::BackendKind;
use anthroxy::stats::StatsRecord;
use axum::body::Body;
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::{Value, json};
use support::mock_upstream::{Received, echo};
use support::openai::{chunk, config_with_openai_backend};
use support::router::{config_with_backend, messages_body};
use support::{MockUpstream, TestRouter};

fn body(model: &str, stream: bool) -> Value {
    let mut body = messages_body(model);
    body["stream"] = Value::Bool(stream);
    body
}

/// Waits until `count` request directories carry a finished `meta.json`
/// (one with `outcome`). Files are renamed into place, so a present file is a
/// complete file.
async fn wait_for_entries(dir: &Path, count: usize) -> Vec<PathBuf> {
    for _ in 0..100 {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).collect())
            .unwrap_or_default();
        entries.sort();
        let finished = entries
            .iter()
            .filter(|e| {
                std::fs::read(e.join("meta.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .is_some_and(|m| m.get("outcome").is_some())
            })
            .count();
        if finished >= count {
            return entries;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let listing = walkdir(dir);
    panic!(
        "body log never reached {count} complete entries in {}; found {listing:?}",
        dir.display()
    );
}

fn walkdir(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            out.push(e.path().display().to_string());
            if e.path().is_dir() {
                out.extend(walkdir(&e.path()));
            }
        }
    }
    out
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap())
        .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[tokio::test]
async fn records_request_and_json_response() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!(
        "[backends.mock.headers]\ncf-access-client-secret = \"forced-secret\"\n[logging]\nbody_dir = \"{}\"\n",
        dir.path().join("bodies").display()
    );
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;

    let res = router
        .post("/v1/messages", &body("fast", false))
        .header("anthropic-beta", "x-beta")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let request_id = res.headers()["x-request-id"].to_str().unwrap().to_owned();
    let _ = res.bytes().await.unwrap();

    let entries = wait_for_entries(&dir.path().join("bodies"), 1).await;
    let entry = &entries[0];
    assert!(
        entry
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with(&request_id),
        "{entry:?}"
    );

    let request = read_json(&entry.join("request.json"));
    assert_eq!(
        request["model"], "mock-fast-v1",
        "the body as sent upstream"
    );

    let response = read_json(&entry.join("response.json"));
    assert_eq!(response["echo"]["body"]["model"], "mock-fast-v1");

    let meta = read_json(&entry.join("meta.json"));
    assert_eq!(meta["request_id"], request_id);
    assert_eq!(meta["backend"], "mock");
    assert_eq!(meta["model"], "fast");
    assert_eq!(meta["requested_model"], "fast");
    assert_eq!(meta["upstream_model"], "mock-fast-v1");
    assert_eq!(meta["stream"], false);
    assert_eq!(meta["method"], "POST");
    assert_eq!(meta["path"], "/v1/messages");
    assert_eq!(meta["status"], 200);
    assert_eq!(meta["attempts"], 1);
    assert_eq!(meta["outcome"], "complete");
    assert!(meta["response_bytes"].as_u64().unwrap() > 0);
    assert!(meta["duration_ms"].is_number());
    assert_eq!(meta["response_headers"]["content-type"], "application/json");
}

/// The recording is the header set the backend saw: nothing the router or its
/// HTTP client added is missing from it, each header says where it came from,
/// and no secret is written.
#[tokio::test]
async fn the_recording_names_every_header_the_backend_saw() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "router-test-token"

[backends.mock]
url = "{}"
credential = {{ kind = "static", value = "backend-secret-key" }}
anthropic_beta = ["oauth-2025-04-20"]
drop_headers = ["@claude-code"]
headers = {{ "cf-access-client-secret" = "forced-secret", "x-gateway-route" = "gateway" }}

[[models]]
id = "fast"
backend = "mock"
upstream_model = "mock-fast-v1"

[logging]
body_dir = "{}"
"#,
        upstream.url(),
        dir.path().display()
    );
    let router = TestRouter::start(&config).await;

    let res = router
        .post("/v1/messages", &body("fast", false))
        .header("anthropic-beta", "x-beta")
        .header("x-app", "cli")
        .header("x-gateway-route", "from-the-client")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let _ = res.bytes().await.unwrap();

    let entries = wait_for_entries(dir.path(), 1).await;
    let meta = read_json(&entries[0].join("meta.json"));
    let recorded: Vec<(String, String, String)> = meta["request_headers"]
        .as_array()
        .expect("request_headers is a list of {name, value, source}")
        .iter()
        .map(|h| {
            (
                h["name"].as_str().unwrap().to_owned(),
                h["value"].as_str().unwrap().to_owned(),
                h["source"].as_str().unwrap().to_owned(),
            )
        })
        .collect();

    let response = read_json(&entries[0].join("response.json"));
    let mut seen: Vec<String> = response["echo"]["headers"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    seen.sort();
    let mut names: Vec<String> = recorded.iter().map(|(name, ..)| name.clone()).collect();
    names.sort();
    assert_eq!(names, seen, "every header the backend saw is recorded");

    let by_name = |name: &str| {
        recorded
            .iter()
            .find(|(n, ..)| n == name)
            .map(|(_, value, source)| (value.as_str(), source.as_str()))
            .unwrap_or_else(|| panic!("{name} not recorded: {recorded:?}"))
    };
    assert_eq!(
        by_name("authorization"),
        ("Bearer <redacted>", "credential"),
        "the credential is named and its value is not written"
    );
    assert_eq!(
        by_name("cf-access-client-secret"),
        ("<redacted>", "backend"),
        "a forced header may be a secret; the source says it came from the config"
    );
    assert_eq!(
        by_name("anthropic-beta"),
        ("x-beta,oauth-2025-04-20", "backend")
    );
    assert_eq!(by_name("content-type"), ("application/json", "default"));
    assert_eq!(by_name("host").1, "transport");

    let dropped: Vec<(String, String, String)> = meta["dropped_headers"]
        .as_array()
        .expect("dropped_headers is a list of {name, value, reason}")
        .iter()
        .map(|h| {
            (
                h["name"].as_str().unwrap().to_owned(),
                h["value"].as_str().unwrap().to_owned(),
                h["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let dropped_by_name = |name: &str| {
        dropped
            .iter()
            .find(|(n, ..)| n == name)
            .map(|(_, value, reason)| (value.as_str(), reason.as_str()))
            .unwrap_or_else(|| panic!("{name} not recorded as dropped: {dropped:?}"))
    };
    assert_eq!(
        dropped_by_name("x-api-key"),
        ("<redacted>", "client_credential"),
        "the token the client authenticated with is named, never written"
    );
    assert_eq!(dropped_by_name("x-app").1, "drop_headers");
    assert_eq!(
        dropped_by_name("x-app").0,
        "cli",
        "a dropped value is shown"
    );
    assert_eq!(
        dropped_by_name("x-gateway-route"),
        ("from-the-client", "overridden"),
        "a value the backend's `headers` replaced never reached it either"
    );
    assert_eq!(
        by_name("x-gateway-route"),
        ("<redacted>", "backend"),
        "and the backend's own value is what arrived"
    );
    let both: Vec<&String> = names
        .iter()
        .filter(|name| dropped.iter().any(|(n, ..)| n == *name))
        .collect();
    assert_eq!(
        both,
        ["content-length", "host", "x-gateway-route"],
        "a name is in both reports only when the HTTP client reframed it or the backend replaced the client's value"
    );
    assert_ne!(
        dropped_by_name("host").0,
        by_name("host").0,
        "the client addressed the router; the backend is addressed instead"
    );
}

/// What the configuration read off the client's request is recorded as
/// sent: a forced header as a secret, a body field as part of the body.
#[tokio::test]
async fn the_recording_holds_what_a_placeholder_became() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "router-test-token"

[backends.mock]
url = "{}"
headers = {{ "x-session-id" = "gw-secret-{{header:x-claude-code-session-id}}" }}
set_fields = {{ "extraData.sessionId" = "cc-{{header:x-claude-code-session-id}}" }}

[[models]]
id = "fast"
backend = "mock"

[logging]
body_dir = "{}"
"#,
        upstream.url(),
        dir.path().display()
    );
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &body("fast", false))
        .header("x-claude-code-session-id", "s-1")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let _ = res.bytes().await.unwrap();

    let entries = wait_for_entries(dir.path(), 1).await;
    let meta = std::fs::read_to_string(entries[0].join("meta.json")).unwrap();
    assert!(!meta.contains("gw-secret"), "{meta}");
    let meta: Value = serde_json::from_str(&meta).unwrap();
    let forced = meta["request_headers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == "x-session-id")
        .expect("the header the backend saw is recorded");
    assert_eq!(forced["value"], "<redacted>");
    assert_eq!(forced["source"], "backend");
    assert_eq!(
        read_json(&entries[0].join("request.json"))["extraData"]["sessionId"],
        "cc-s-1"
    );
    assert_eq!(
        upstream.last().header("x-session-id"),
        Some("gw-secret-s-1")
    );
}

#[tokio::test]
async fn a_recorded_response_stops_growing_at_the_cap() {
    let cap = anthroxy::observability::MAX_RECORDED_RESPONSE_BYTES;
    let frame = format!("data: {}\n\n", "x".repeat(1024 * 1024 - 8));
    let frames = cap / frame.len() + 2;
    let upstream = MockUpstream::start(move |_| {
        let frame = frame.clone();
        let events = futures_util::stream::iter(0..frames)
            .map(move |_| Ok::<_, std::io::Error>(frame.clone()));
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(events))
            .unwrap()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;
    let res = router
        .post("/v1/messages", &body("smart", true))
        .send()
        .await
        .unwrap();
    let relayed = res.bytes().await.unwrap().len();
    assert!(relayed > cap, "the client still gets everything");

    let entries = wait_for_entries(dir.path(), 1).await;
    let meta = read_json(&entries[0].join("meta.json"));
    assert_eq!(meta["truncated"], true, "{meta}");
    assert_eq!(meta["response_bytes"], relayed);
    let recorded = std::fs::metadata(entries[0].join("response.sse"))
        .unwrap()
        .len();
    assert!(recorded as usize <= cap, "{recorded}");
}

/// A pruned or deleted entry stays gone: the rest of its stream is dropped
/// rather than recreating the directory with a torso of the response.
#[tokio::test]
async fn an_entry_deleted_while_recording_is_not_recreated() {
    let upstream = MockUpstream::start(|_| {
        let events = futures_util::stream::iter(0..6).then(|i| async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            Ok::<_, std::io::Error>(format!("data: {{\"n\":{i}}}\n\n"))
        });
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(events))
            .unwrap()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;
    let res = router
        .post("/v1/messages", &body("smart", true))
        .send()
        .await
        .unwrap();
    let mut entries = Vec::new();
    for _ in 0..50 {
        entries = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .collect();
        if !entries.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(entries.len(), 1);
    std::fs::remove_dir_all(&entries[0]).unwrap();
    let text = res.text().await.unwrap();
    assert_eq!(text.matches("data:").count(), 6);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let left: Vec<PathBuf> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn records_sse_stream_after_completion() {
    let upstream = MockUpstream::start(|_| {
        let events = futures_util::stream::iter(0..3).then(|i| async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok::<_, std::io::Error>(format!("data: {{\"n\":{i}}}\n\n"))
        });
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(events))
            .unwrap()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;

    let res = router
        .post("/v1/messages", &body("smart", true))
        .send()
        .await
        .unwrap();
    let text = res.text().await.unwrap();
    assert_eq!(text.matches("data:").count(), 3);

    let entries = wait_for_entries(dir.path(), 1).await;
    let sse = std::fs::read_to_string(entries[0].join("response.sse")).unwrap();
    assert_eq!(sse, text, "stream recorded verbatim");
    let meta = read_json(&entries[0].join("meta.json"));
    assert_eq!(meta["stream"], true);
    assert_eq!(meta["outcome"], "complete");
    assert_eq!(meta["response_bytes"], text.len());
}

#[tokio::test]
async fn records_upstream_error_bodies_too() {
    let upstream = MockUpstream::start(|_| {
        Response::builder()
            .status(500)
            .header("content-type", "text/plain")
            .body(Body::from("boom"))
            .unwrap()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;

    let res = router
        .post("/v1/messages", &body("fast", false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 500);

    let entries = wait_for_entries(dir.path(), 1).await;
    assert_eq!(
        std::fs::read_to_string(entries[0].join("response.bin")).unwrap(),
        "boom"
    );
    let meta = read_json(&entries[0].join("meta.json"));
    assert_eq!(meta["status"], 500);
    assert_eq!(meta["outcome"], "complete");
}

#[tokio::test]
async fn records_a_stream_that_broke_off_mid_body() {
    // Headers and one event go out, then the backend drops the connection.
    let upstream = MockUpstream::start(|_| {
        let chunks = futures_util::stream::iter(0..2).then(|i| async move {
            tokio::time::sleep(Duration::from_millis(20 * i)).await;
            if i == 0 {
                Ok("event: ping\ndata: {}\n\n")
            } else {
                Err(std::io::Error::other("connection reset"))
            }
        });
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(chunks))
            .unwrap()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!(
        "[logging]\nbody_dir = \"{}\"\n",
        dir.path().join("bodies").display()
    );
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;

    let res = router
        .post("/v1/messages", &body("fast", true))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "the status was already on its way");
    assert!(res.bytes().await.is_err(), "the body ends unfinished");

    let entries = wait_for_entries(&dir.path().join("bodies"), 1).await;
    let meta = read_json(&entries[0].join("meta.json"));
    assert_eq!(meta["status"], 200);
    assert!(
        meta["outcome"]
            .as_str()
            .unwrap()
            .starts_with("upstream_error:"),
        "{meta}"
    );
    let recorded = std::fs::read_to_string(entries[0].join("response.sse")).unwrap();
    assert_eq!(
        recorded, "event: ping\ndata: {}\n\n",
        "what did arrive is kept"
    );
}

#[tokio::test]
async fn records_a_request_that_never_reached_the_backend() {
    let dir = tempfile::tempdir().unwrap();
    let extra = format!(
        "[logging]\nbody_dir = \"{}\"\n\n[upstream]\nretries = 0\n",
        dir.path().join("bodies").display()
    );
    // Nothing listens there.
    let router = TestRouter::start(&config_with_backend("http://127.0.0.1:1", &extra)).await;

    let res = router
        .post("/v1/messages", &body("fast", false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 502);

    let entries = wait_for_entries(&dir.path().join("bodies"), 1).await;
    let meta = read_json(&entries[0].join("meta.json"));
    assert_eq!(meta["backend"], "mock");
    assert!(
        meta["outcome"]
            .as_str()
            .unwrap()
            .starts_with("upstream_error:"),
        "{meta}"
    );
    assert!(meta.get("status").is_none(), "no response ever arrived");
}

#[tokio::test]
async fn one_directory_per_request() {
    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;
    for _ in 0..3 {
        router
            .post("/v1/messages", &body("fast", false))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
    }
    let entries = wait_for_entries(dir.path(), 3).await;
    assert_eq!(entries.len(), 3);
}

/// The recording is the conversation itself, so it must not be readable by
/// other users of the machine — `logging.body_dir` is often a shared path.
#[cfg(unix)]
#[tokio::test]
async fn recordings_are_private_to_the_user_running_the_router() {
    use std::os::unix::fs::PermissionsExt;

    let upstream = MockUpstream::start(echo).await;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("bodies");
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", root.display());
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;

    let res = router
        .post("/v1/messages", &body("fast", false))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let _ = res.bytes().await.unwrap();

    let entries = wait_for_entries(&root, 1).await;
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&root), 0o700, "body log root");
    assert_eq!(mode(&entries[0]), 0o700, "entry directory");
    for name in ["request.json", "response.json", "meta.json"] {
        assert_eq!(mode(&entries[0].join(name)), 0o600, "{name}");
    }
}

/// A stream is only worth watching while it runs, so the response file grows
/// as chunks arrive rather than appearing whole at the end.
#[tokio::test]
async fn records_a_stream_chunk_by_chunk_while_it_runs() {
    let upstream = MockUpstream::start(|_| {
        // Big enough that a chunk crosses the flush threshold on its own.
        let events = futures_util::stream::iter(0..6).then(|i| async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            Ok::<_, std::io::Error>(format!(
                "data: {{\"n\":{i},\"pad\":\"{}\"}}\n\n",
                "x".repeat(16 * 1024)
            ))
        });
        Response::builder()
            .status(200)
            .header("content-type", "text/event-stream")
            .body(Body::from_stream(events))
            .unwrap()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let router = TestRouter::start(&config_with_backend(&upstream.url(), &extra)).await;

    let mut res = router
        .post("/v1/messages", &body("smart", true))
        .send()
        .await
        .unwrap()
        .bytes_stream();

    // Read two events, then look at the log while four are still to come.
    let mut read = 0;
    while read < 2 {
        let chunk = res.next().await.expect("stream ended early").unwrap();
        read += chunk.iter().filter(|b| **b == b'\n').count() / 2;
    }
    let partial = wait_for_growing_response(dir.path()).await;
    assert!(
        partial > 0,
        "the response file should hold what has arrived, not wait for the end"
    );

    while let Some(chunk) = res.next().await {
        chunk.unwrap();
    }
    let entries = wait_for_entries(dir.path(), 1).await;
    let sse = std::fs::read_to_string(entries[0].join("response.sse")).unwrap();
    assert_eq!(
        sse.matches("data:").count(),
        6,
        "every event ends up recorded"
    );
    assert!(
        sse.len() > partial,
        "the file kept growing after the look, not rewritten from scratch"
    );
}

/// Bytes in the one entry's response file, once it has any. The wait is
/// bounded well under what the rest of the stream takes, so seeing bytes here
/// means they were written while the exchange was still running.
async fn wait_for_growing_response(dir: &Path) -> usize {
    for _ in 0..20 {
        let entry = std::fs::read_dir(dir)
            .ok()
            .and_then(|rd| rd.flatten().map(|e| e.path()).next());
        if let Some(entry) = entry {
            let size = crate::support::body_log::response_size(&entry);
            if size > 0 {
                return size;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no response bytes were recorded while the stream was running");
}

/// One exchange as each of its records tells it.
struct Records {
    view: ExchangeView,
    stats: StatsRecord,
    meta: Value,
    response: String,
}

impl Records {
    /// Every record says the exchange failed, and those that say why give
    /// `reason`.
    fn assert_failed(&self, case: &str, reason: &str) {
        assert_eq!(self.view.outcome, Some(Outcome::Error), "{case}");
        assert_eq!(self.stats.outcome, Outcome::Error, "{case}");
        let error = self.view.error.as_deref().unwrap_or_default();
        assert!(error.contains(reason), "{case}: {error}");
        let outcome = self.meta["outcome"].as_str().unwrap();
        assert!(
            outcome.starts_with("upstream_error: ") && outcome.contains(reason),
            "{case}: {outcome}"
        );
    }
}

/// Sends one request to a backend of `kind` that answers with `answer`, has
/// `read` consume the response, and collects what the router recorded of it.
async fn records_of(
    kind: BackendKind,
    stream: bool,
    answer: impl Fn(&Received) -> Response + Send + Sync + 'static,
    read: impl AsyncFnOnce(reqwest::Response),
) -> Records {
    let upstream = MockUpstream::start(answer).await;
    let dir = tempfile::tempdir().unwrap();
    let extra = format!("[logging]\nbody_dir = \"{}\"\n", dir.path().display());
    let (config, model) = match kind {
        BackendKind::OpenAi => (config_with_openai_backend(&upstream.url(), &extra), "qwen"),
        _ => (config_with_backend(&upstream.url(), &extra), "fast"),
    };
    let router = TestRouter::start(&config).await;
    let res = router
        .post("/v1/messages", &body(model, stream))
        .send()
        .await
        .unwrap();
    read(res).await;

    let entry = wait_for_entries(dir.path(), 1).await.remove(0);
    let meta = read_json(&entry.join("meta.json"));
    let response = ["response.sse", "response.json"]
        .iter()
        .find_map(|file| std::fs::read_to_string(entry.join(file)).ok())
        .unwrap();
    for _ in 0..100 {
        let line = std::fs::read_dir(&router.stats_dir)
            .ok()
            .and_then(|mut files| files.next())
            .and_then(|file| std::fs::read_to_string(file.unwrap().path()).ok())
            .filter(|lines| lines.ends_with('\n'));
        if let Some(line) = line {
            return Records {
                view: router.reload.activity.recent()[0].as_ref().clone(),
                stats: serde_json::from_str(line.trim()).unwrap(),
                meta,
                response,
            };
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no statistics line was written");
}

async fn read_whole(res: reqwest::Response) {
    let _ = res.bytes().await;
}

/// A `200` with `content_type` whose body is `text`.
fn answer(content_type: &'static str, text: &str) -> Response {
    Response::builder()
        .status(200)
        .header("content-type", content_type)
        .body(Body::from(text.to_owned()))
        .unwrap()
}

const JSON: &str = "application/json";
const SSE: &str = "text/event-stream";
const OVERLOADED: &str = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"too busy\"}}\n\n";

#[tokio::test]
async fn every_record_says_an_answer_could_not_be_translated() {
    let hi = chunk(json!({"role": "assistant", "content": "hi"}), None);
    let broken_midway = format!("{hi}data: {{broken\n\n{hi}data: [DONE]\n\n");
    // Without its blank line the last event is read only once the body ends.
    let broken_last = format!("{hi}data: {{broken");
    let aborted = json!({"choices": [{"message": {"role": "assistant", "content": "hi"}, "finish_reason": "abort"}]})
        .to_string();
    let aborted_stream = format!("{hi}{}data: [DONE]\n\n", chunk(json!({}), Some("abort")));
    for (case, stream, content_type, sent, status, reason) in [
        ("document", false, JSON, "not json", 502, "cannot translate"),
        (
            "document for a stream",
            true,
            JSON,
            "not json",
            502,
            "cannot translate",
        ),
        (
            "event midway",
            true,
            SSE,
            &broken_midway,
            200,
            "malformed event",
        ),
        (
            "last event",
            true,
            SSE,
            &broken_last,
            200,
            "malformed event",
        ),
        ("no event", true, SSE, "", 200, "without a response"),
        ("aborted", false, JSON, &aborted, 502, "aborted the answer"),
        ("aborted", true, JSON, &aborted, 200, "aborted the answer"),
        (
            "aborted",
            true,
            SSE,
            &aborted_stream,
            200,
            "aborted the answer",
        ),
    ] {
        let text = sent.to_owned();
        let records = records_of(
            BackendKind::OpenAi,
            stream,
            move |_| answer(content_type, &text),
            read_whole,
        )
        .await;
        records.assert_failed(case, reason);
        assert_eq!(records.view.status, Some(status), "{case}");
        assert_eq!(records.stats.status, Some(status), "{case}");
        assert_eq!(records.meta["status"], 200, "{case}: the backend's own");
        assert_eq!(records.response, sent, "{case}: the backend's own bytes");
    }
}

/// The status and the outcome alone do not say why; the reason is the one the
/// exchange gives, on one line.
#[tokio::test]
async fn an_error_status_is_recorded_with_its_reason() {
    use BackendKind::{Anthropic, OpenAi};
    for (kind, status, sent, reason) in [
        (
            Anthropic,
            400,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad field"}}"#,
            "invalid_request_error: bad field",
        ),
        (
            Anthropic,
            500,
            r#"{"error":{"message":"1 validation error:\n  tool type"}}"#,
            "1 validation error: tool type",
        ),
        (
            OpenAi,
            500,
            r#"{"error":{"message":"no healthy upstream","type":"server_error"}}"#,
            "no healthy upstream",
        ),
        (
            OpenAi,
            400,
            r#"{"error":"Model does not support images. Please use a model that does."}"#,
            "does not support images",
        ),
    ] {
        let records = records_of(
            kind,
            false,
            move |_| {
                let mut response = answer(JSON, sent);
                *response.status_mut() = status.try_into().unwrap();
                response
            },
            read_whole,
        )
        .await;
        let error = records.meta["error"].as_str().unwrap_or_default();
        assert!(error.contains(reason), "{sent}: {error}");
        let exchange = records.view.error.unwrap();
        let words: Vec<_> = exchange.split_whitespace().collect();
        assert_eq!(error, words.join(" "), "{sent}");
        assert_eq!(records.meta["status"], status, "{sent}");
        assert_eq!(records.meta["outcome"], "complete", "{sent}");
        assert_eq!(records.response, sent, "the backend's own bytes");
    }
}

#[tokio::test]
async fn every_record_says_a_200_carried_an_error() {
    let openai_document = r#"{"error":{"message":"too busy","type":"server_error"}}"#;
    let openai_event = format!("data: {openai_document}\n\ndata: [DONE]\n\n");
    let anthropic_document =
        r#"{"type":"error","error":{"type":"overloaded_error","message":"too busy"}}"#;
    for (case, kind, stream, content_type, sent) in [
        (
            "openai document",
            BackendKind::OpenAi,
            false,
            JSON,
            openai_document,
        ),
        (
            "openai document for a stream",
            BackendKind::OpenAi,
            true,
            JSON,
            openai_document,
        ),
        (
            "openai event",
            BackendKind::OpenAi,
            true,
            SSE,
            &openai_event,
        ),
        (
            "anthropic document",
            BackendKind::Anthropic,
            false,
            JSON,
            anthropic_document,
        ),
        (
            "anthropic document for a stream",
            BackendKind::Anthropic,
            true,
            JSON,
            anthropic_document,
        ),
        (
            "anthropic event",
            BackendKind::Anthropic,
            true,
            SSE,
            OVERLOADED,
        ),
    ] {
        let text = sent.to_owned();
        let records = records_of(
            kind,
            stream,
            move |_| answer(content_type, &text),
            read_whole,
        )
        .await;
        records.assert_failed(case, "too busy");
        assert_eq!(records.response, sent, "{case}");
    }
}

/// Claude Code hangs up on an `error` event, before the backend is done.
#[tokio::test]
async fn a_client_that_leaves_on_an_error_event_does_not_hide_the_error() {
    let broken = format!(
        "{}data: {{broken\n\n",
        chunk(json!({"role": "assistant", "content": "hi"}), None)
    );
    for (kind, sent, reason) in [
        (BackendKind::OpenAi, broken.as_str(), "malformed event"),
        (BackendKind::Anthropic, OVERLOADED, "too busy"),
    ] {
        let text = sent.to_owned();
        let records = records_of(
            kind,
            true,
            move |_| {
                let first = futures_util::stream::iter([Ok::<_, std::io::Error>(text.clone())]);
                Response::builder()
                    .header("content-type", SSE)
                    .body(Body::from_stream(
                        first.chain(futures_util::stream::pending()),
                    ))
                    .unwrap()
            },
            async |mut res: reqwest::Response| {
                let mut read = String::new();
                while !read.contains("event: error") {
                    let chunk = res.chunk().await.unwrap().expect("an error event");
                    read.push_str(std::str::from_utf8(&chunk).unwrap());
                }
            },
        )
        .await;
        records.assert_failed(&format!("{kind:?}"), reason);
    }
}

#[tokio::test]
async fn every_record_names_the_backend_that_broke_off_a_stream() {
    let hi = chunk(json!({"role": "assistant", "content": "hi"}), None);
    for (kind, first) in [
        (BackendKind::Anthropic, "event: ping\ndata: {}\n\n"),
        (BackendKind::OpenAi, hi.as_str()),
    ] {
        let first = first.to_owned();
        let records = records_of(
            kind,
            true,
            move |_| {
                let first = first.clone();
                let chunks = futures_util::stream::once(async { Ok(first) }).chain(
                    futures_util::stream::once(async {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        Err(std::io::Error::other("connection reset"))
                    }),
                );
                Response::builder()
                    .header("content-type", SSE)
                    .body(Body::from_stream(chunks))
                    .unwrap()
            },
            read_whole,
        )
        .await;
        records.assert_failed(&format!("{kind:?}"), "error decoding response body");
        let outcome = records.meta["outcome"].as_str().unwrap();
        assert!(
            outcome.starts_with("upstream_error: backend `mock` broke off its response: "),
            "{kind:?}: {outcome}"
        );
        if kind == BackendKind::Anthropic {
            assert_eq!(
                records.view.error.as_deref(),
                outcome.strip_prefix("upstream_error: "),
                "the client saw no text, so both records give the same one"
            );
        }
    }
}

/// The client got the whole answer: a connection lost after `[DONE]` took
/// nothing from it.
#[tokio::test]
async fn every_record_calls_an_answer_whole_when_only_its_connection_broke_off() {
    let whole = format!(
        "{}{}data: [DONE]\n\n",
        chunk(json!({"role": "assistant", "content": "hi"}), None),
        chunk(json!({}), Some("stop")),
    );
    let records = records_of(
        BackendKind::OpenAi,
        true,
        move |_| {
            let whole = whole.clone();
            let chunks = futures_util::stream::once(async { Ok(whole) }).chain(
                futures_util::stream::once(async {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Err(std::io::Error::other("connection reset"))
                }),
            );
            Response::builder()
                .header("content-type", SSE)
                .body(Body::from_stream(chunks))
                .unwrap()
        },
        read_whole,
    )
    .await;
    assert_eq!(records.view.outcome, Some(Outcome::Complete));
    assert_eq!(records.view.error, None);
    assert_eq!(records.meta["outcome"], "complete");
}

#[tokio::test]
async fn an_error_event_is_the_reason_even_when_the_stream_then_breaks_off() {
    let event = "data: {\"error\":{\"message\":\"too busy\",\"type\":\"server_error\"}}\n\n";
    for (kind, event) in [
        (BackendKind::Anthropic, OVERLOADED),
        (BackendKind::OpenAi, event),
    ] {
        let records = records_of(
            kind,
            true,
            move |_| {
                let chunks = futures_util::stream::iter(0..2).then(move |i| async move {
                    tokio::time::sleep(Duration::from_millis(20 * i)).await;
                    if i == 0 {
                        Ok(event)
                    } else {
                        Err(std::io::Error::other("connection reset"))
                    }
                });
                Response::builder()
                    .header("content-type", SSE)
                    .body(Body::from_stream(chunks))
                    .unwrap()
            },
            read_whole,
        )
        .await;
        records.assert_failed(&format!("{kind:?}"), "too busy");
    }
}

/// An Anthropic stream still reaches the client as it came; a translated one
/// ends in an `error` event.
#[tokio::test]
async fn every_record_says_a_stream_ended_without_its_end() {
    let start = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"m\",\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n";
    let quoting = format!(
        "{start}event: content_block_delta\ndata: {{\"type\":\"content_block_delta\",\"index\":0,\"delta\":{{\"type\":\"text_delta\",\"text\":\"\\\"message_stop\\\"\"}}}}\n\n"
    );
    let hi = chunk(json!({"role": "assistant", "content": "hi"}), None);
    for (case, kind, sent, last) in [
        ("message left open", BackendKind::Anthropic, start, start),
        (
            "its end only quoted",
            BackendKind::Anthropic,
            &quoting,
            &quoting,
        ),
        ("nothing sent", BackendKind::Anthropic, "", ""),
        (
            "openai",
            BackendKind::OpenAi,
            &hi,
            "without a finish_reason or [DONE]\"}}\n\n",
        ),
    ] {
        let text = sent.to_owned();
        let records = records_of(
            kind,
            true,
            move |_| answer(SSE, &text),
            async |res: reqwest::Response| {
                let got = res.text().await.expect("the body still ends cleanly");
                assert!(got.ends_with(last), "{case}: {got}");
            },
        )
        .await;
        records.assert_failed(case, "the backend ended the stream early");
    }
}

#[tokio::test]
async fn a_stream_with_either_openai_ending_is_complete() {
    let hi = chunk(json!({"role": "assistant", "content": "hi"}), None);
    let reason = chunk(json!({}), Some("stop"));
    for sent in [
        format!("{hi}{reason}"),
        format!("{hi}data: [DONE]\n\n"),
        // The last event is read only once the body ends.
        format!("{hi}{}", reason.trim_end()),
    ] {
        let text = sent.clone();
        let records = records_of(
            BackendKind::OpenAi,
            true,
            move |_| answer(SSE, &text),
            read_whole,
        )
        .await;
        assert_eq!(records.view.outcome, Some(Outcome::Complete), "{sent}");
        assert_eq!(records.stats.outcome, Outcome::Complete, "{sent}");
        assert_eq!(records.meta["outcome"], "complete", "{sent}");
    }
}
