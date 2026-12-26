//! The intercepting listener (ADR-0023), with both intercepted hosts pointed
//! at a mock origin through `intercept.origins`.

mod support;

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use futures_util::StreamExt;

use serde_json::{Value, json};
use support::mock_upstream::{Received, echo, json_response};
use support::router::{
    assert_thread_refused, config_with_backend, image_body, messages_body, thread_body,
};
use support::{MockUpstream, TestRouter};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SUBSCRIPTION: &str = "Bearer sk-ant-oat01-subscription";

/// A URL at which Claude Code is built to continue a thread (ADR-0027).
const THREAD_URL: &str = "/v1/messages/threads/thread_01/messages?beta=true";

/// A router with a backend at `backend`, intercepting with a fresh CA in
/// `ca_dir` and both hosts' origin at `origin`.
async fn router(backend: &str, origin: &str, ca_dir: &Path) -> TestRouter {
    router_with("", backend, origin, ca_dir).await
}

/// [`router`] with `smart` added to the `smart` model's table.
async fn router_with(smart: &str, backend: &str, origin: &str, ca_dir: &Path) -> TestRouter {
    anthroxy::intercept::ca::init(ca_dir).unwrap();
    TestRouter::start(&config_with_backend(
        backend,
        &format!(
            r#"{smart}
[intercept]
listen = "127.0.0.1:0"
ca_dir = "{}"

[intercept.origins]
"api.anthropic.com" = "{origin}"
"claude.ai" = "{origin}"
"#,
            ca_dir.display()
        ),
    ))
    .await
}

/// A client sending everything through the intercepting listener and
/// trusting its CA only.
fn client(router: &TestRouter, ca_dir: &Path) -> reqwest::Client {
    let pem = std::fs::read(ca_dir.join(anthroxy::intercept::ca::CERT_FILE)).unwrap();
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{}", router.intercept.unwrap())).unwrap())
        .tls_built_in_root_certs(false)
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .build()
        .unwrap()
}

/// A subscription's `POST` of `body` to `path` on the intercepted API host.
fn api_post(
    router: &TestRouter,
    ca_dir: &Path,
    path: &str,
    body: &Value,
) -> reqwest::RequestBuilder {
    client(router, ca_dir)
        .post(format!("https://api.anthropic.com{path}"))
        .header("authorization", SUBSCRIPTION)
        .json(body)
}

/// A TCP server that writes back what it reads, one connection at a time.
async fn echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = stream.split();
                let _ = tokio::io::copy(&mut read, &mut write).await;
            });
        }
    });
    addr
}

/// Sends `CONNECT target` and returns the stream once the listener answered
/// 200, or the status line it answered instead.
async fn connect(proxy: SocketAddr, target: &str) -> Result<TcpStream, String> {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    stream
        .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if stream.read(&mut byte).await.unwrap() == 0 {
            break;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    match head.starts_with("HTTP/1.1 200") {
        true => Ok(stream),
        false => Err(head.lines().next().unwrap_or_default().to_owned()),
    }
}

/// A TLS stream to `api.anthropic.com` through `proxy`, terminated by the
/// router and trusting the CA in `ca_dir`.
async fn terminated(
    proxy: SocketAddr,
    ca_dir: &Path,
) -> tokio_rustls::client::TlsStream<TcpStream> {
    use std::sync::Arc;
    use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
    use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::ring};

    let mut roots = RootCertStore::empty();
    roots
        .add(
            CertificateDer::from_pem_file(ca_dir.join(anthroxy::intercept::ca::CERT_FILE)).unwrap(),
        )
        .unwrap();
    let tls = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let stream = connect(proxy, "api.anthropic.com:443").await.unwrap();
    tokio_rustls::TlsConnector::from(Arc::new(tls))
        .connect(ServerName::try_from("api.anthropic.com").unwrap(), stream)
        .await
        .unwrap()
}

/// Writes `bytes` and reads as many back.
async fn round_trip(stream: &mut TcpStream, bytes: &[u8]) -> Vec<u8> {
    stream.write_all(bytes).await.unwrap();
    let mut back = vec![0; bytes.len()];
    stream.read_exact(&mut back).await.unwrap();
    back
}

#[tokio::test]
async fn a_configured_model_takes_its_route_and_the_subscription_stays_behind() {
    let backend = MockUpstream::start(echo).await;
    let origin = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), &origin.url(), ca.path()).await;

    let res = client(&router, ca.path())
        .post("https://api.anthropic.com/v1/messages?beta=true")
        .header("authorization", SUBSCRIPTION)
        .header("anthropic-version", "2023-06-01")
        .json(&messages_body("fast"))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    let sent = backend.last();
    assert_eq!(sent.json()["model"], "mock-fast-v1");
    assert_eq!(
        sent.header("authorization"),
        Some("Bearer backend-secret-key"),
        "the backend's credential, not the subscription"
    );
    assert!(origin.received().is_empty());
}

#[tokio::test]
async fn an_image_for_a_model_that_takes_none_is_refused_here_too() {
    let backend = MockUpstream::start(echo).await;
    let origin = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router_with("images = false", &backend.url(), &origin.url(), ca.path()).await;
    let res = client(&router, ca.path())
        .post("https://api.anthropic.com/v1/messages?beta=true")
        .header("authorization", SUBSCRIPTION)
        .header("user-agent", "claude-cli/2.1.357 (external, cli)")
        .json(&image_body("smart"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(
        body["error"]["message"],
        "smart does not support image input."
    );
    assert!(backend.received().is_empty());
    assert!(origin.received().is_empty());
}

#[tokio::test]
async fn a_threaded_request_for_a_routed_model_is_refused_here_too() {
    let backend = MockUpstream::start(echo).await;
    let origin = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), &origin.url(), ca.path()).await;
    for (path, body) in [
        ("/v1/messages?beta=true", thread_body("smart")),
        (THREAD_URL, messages_body("smart")),
    ] {
        assert_thread_refused(api_post(&router, ca.path(), path, &body), "smart", path).await;
    }
    assert!(backend.received().is_empty());
    assert!(origin.received().is_empty());
}

#[tokio::test]
async fn a_routed_model_stays_off_the_origin_on_any_messages_path() {
    let backend = MockUpstream::start(echo).await;
    let origin = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), &origin.url(), ca.path()).await;
    let path = "/v1/messages/later?beta=true";
    let res = api_post(&router, ca.path(), path, &messages_body("smart"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert!(origin.received().is_empty());
    let sent = backend.last();
    assert_eq!(sent.path_and_query, path);
    assert_ne!(sent.header("authorization"), Some(SUBSCRIPTION));
}

#[tokio::test]
async fn a_thread_url_that_names_no_routed_model_reaches_the_origin_as_sent() {
    let backend = MockUpstream::start(echo).await;
    let origin = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), &origin.url(), ca.path()).await;
    let mut unnamed = messages_body("smart");
    unnamed.as_object_mut().unwrap().remove("model");
    for body in [messages_body("claude-opus-4-7"), unnamed] {
        let res = api_post(&router, ca.path(), THREAD_URL, &body)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{body}");
        let sent = origin.last();
        assert_eq!(sent.path_and_query, THREAD_URL);
        assert_eq!(sent.header("authorization"), Some(SUBSCRIPTION));
        assert_eq!(sent.json(), body);
    }
    assert!(backend.received().is_empty());
}

#[tokio::test]
async fn any_other_model_reaches_the_origin_as_sent() {
    let backend = MockUpstream::start(echo).await;
    let origin = MockUpstream::start(|_: &Received| {
        json_response(201, json!({"type": "message", "from": "origin"}))
    })
    .await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), &origin.url(), ca.path()).await;
    let body = thread_body("claude-opus-4-7");

    let res = client(&router, ca.path())
        .post("https://api.anthropic.com/v1/messages?beta=true")
        .header("authorization", SUBSCRIPTION)
        .json(&body)
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 201);
    assert_eq!(res.json::<Value>().await.unwrap()["from"], "origin");
    let sent = origin.last();
    assert_eq!(sent.path_and_query, "/v1/messages?beta=true");
    assert_eq!(sent.header("authorization"), Some(SUBSCRIPTION));
    assert_eq!(sent.json(), body);
    assert!(backend.received().is_empty());
}

#[tokio::test]
async fn the_cli_bootstrap_lists_the_configured_models() {
    let origin = MockUpstream::start(|_: &Received| {
        json_response(
            200,
            json!({"additional_model_options": [], "client_data": {"k": 1}}),
        )
    })
    .await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&origin.url(), &origin.url(), ca.path()).await;

    let res = client(&router, ca.path())
        .get("https://api.anthropic.com/api/claude_cli/bootstrap")
        .header("authorization", SUBSCRIPTION)
        .header("accept-encoding", "gzip, br")
        .header("if-none-match", "\"v1\"")
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["client_data"], json!({"k": 1}));
    let options = body["additional_model_options"].as_array().unwrap();
    assert_eq!(options[0]["model"], "fast");
    assert_eq!(options[0]["name"], "Fast Mock");
    assert_eq!(options[1]["model"], "smart");
    let sent = origin.last();
    assert_eq!(sent.header("accept-encoding"), Some("identity"));
    assert_eq!(sent.header("if-none-match"), None);
    assert_eq!(sent.header("authorization"), Some(SUBSCRIPTION));
}

#[tokio::test]
async fn the_desktop_picker_lists_the_configured_models() {
    let row =
        json!({"id": "claude-opus", "name": "Opus", "short_name": "Opus", "description": "d"});
    let origin = MockUpstream::start(move |_: &Received| {
        json_response(
            200,
            json!({"model_selector_config": [{"id": "ccd", "models": [row]}]}),
        )
    })
    .await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&origin.url(), &origin.url(), ca.path()).await;

    let res = client(&router, ca.path())
        .get("https://claude.ai/edge-api/bootstrap/org-1/app_start?statsig_hashing_algorithm=djb2")
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    let body: Value = res.json().await.unwrap();
    let models = body["model_selector_config"][0]["models"]
        .as_array()
        .unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["claude-opus", "fast", "smart"]);
    assert_eq!(models[1]["short_name"], "Fast Mock");
    assert_eq!(
        origin.last().path_and_query,
        "/edge-api/bootstrap/org-1/app_start?statsig_hashing_algorithm=djb2"
    );
}

#[tokio::test]
async fn claude_ai_does_not_route_messages() {
    let backend = MockUpstream::start(echo).await;
    let origin = MockUpstream::start(|_: &Received| json_response(200, json!({"ok": true}))).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), &origin.url(), ca.path()).await;

    let res = client(&router, ca.path())
        .post("https://claude.ai/v1/messages")
        .json(&messages_body("fast"))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    assert!(backend.received().is_empty());
    assert_eq!(origin.last().path_and_query, "/v1/messages");
}

#[tokio::test]
async fn an_upgrade_is_refused() {
    let origin = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&origin.url(), &origin.url(), ca.path()).await;

    let res = client(&router, ca.path())
        .get("https://claude.ai/ws")
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 502);
    assert!(origin.received().is_empty());
}

#[tokio::test]
async fn other_targets_are_tunnelled() {
    let echo = echo_server().await;
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;

    let mut stream = connect(router.intercept.unwrap(), &echo.to_string())
        .await
        .unwrap();

    assert_eq!(
        round_trip(&mut stream, b"\x16\x03\x01any bytes").await,
        b"\x16\x03\x01any bytes"
    );
}

#[tokio::test]
async fn plain_http_is_forwarded_to_its_host_unread() {
    let origin =
        MockUpstream::start(|_: &Received| json_response(201, json!({"from": "origin"}))).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://{}", router.intercept.unwrap())).unwrap())
        .build()
        .unwrap();

    let res = client
        .post(format!("{}/upload?x=1", origin.url()))
        .header("x-trace", "kept")
        .body("payload")
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 201);
    assert_eq!(res.json::<Value>().await.unwrap()["from"], "origin");
    let sent = origin.last();
    assert_eq!(sent.path_and_query, "/upload?x=1");
    assert_eq!(sent.body.as_ref(), b"payload");
    assert_eq!(sent.headers["x-trace"], "kept");
    assert!(!sent.headers.contains_key("proxy-connection"));
}

#[tokio::test]
async fn plain_http_to_an_unreachable_host_is_a_502() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://{}", router.intercept.unwrap())).unwrap())
        .build()
        .unwrap();

    let res = client.get("http://127.0.0.1:9/").send().await.unwrap();

    assert_eq!(res.status(), 502);
}

#[tokio::test]
async fn a_chunked_plain_http_body_is_forwarded_whole() {
    let origin = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://{}", router.intercept.unwrap())).unwrap())
        .build()
        .unwrap();
    let parts = futures_util::stream::iter(["one,", "two,", "three"]).map(Ok::<_, std::io::Error>);

    let res = client
        .post(format!("{}/upload", origin.url()))
        .body(reqwest::Body::wrap_stream(parts))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 200);
    let sent = origin.last();
    assert_eq!(sent.body.as_ref(), b"one,two,three");
    assert_eq!(sent.header("transfer-encoding"), Some("chunked"));
}

#[tokio::test]
async fn an_oversized_request_head_is_a_431() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;
    let mut stream = TcpStream::connect(router.intercept.unwrap()).await.unwrap();
    let head = format!(
        "GET http://127.0.0.1:9/ HTTP/1.1\r\nx-big: {}\r\n\r\n",
        "a".repeat(9 * 1024)
    );

    let _ = stream.write_all(head.as_bytes()).await;
    let mut back = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut back)).await;

    assert!(
        back.starts_with(b"HTTP/1.1 431"),
        "{}",
        String::from_utf8_lossy(&back)
    );
}

#[tokio::test]
async fn an_allow_list_still_serves_a_loopback_peer() {
    let echo = echo_server().await;
    let ca = tempfile::tempdir().unwrap();
    anthroxy::intercept::ca::init(ca.path()).unwrap();
    let router = TestRouter::start(&config_with_backend(
        "http://127.0.0.1:9",
        &format!(
            "[intercept]\nlisten = \"127.0.0.1:0\"\nca_dir = \"{}\"\nallow = [\"10.0.0.0/8\"]\n",
            ca.path().display()
        ),
    ))
    .await;

    let mut stream = connect(router.intercept.unwrap(), &echo.to_string())
        .await
        .unwrap();

    assert_eq!(round_trip(&mut stream, b"through").await, b"through");
}

#[tokio::test]
async fn an_intercepted_host_is_matched_whatever_its_case() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;

    let mut stream = connect(router.intercept.unwrap(), "API.Anthropic.COM:443")
        .await
        .unwrap();
    stream.write_all(b"not a client hello").await.unwrap();
    let mut back = Vec::new();
    let _ = stream.read_to_end(&mut back).await;

    assert_ne!(back, b"not a client hello", "terminated, not tunnelled");
    let body: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["seen"]["connections"]["terminated"]["api.anthropic.com"],
        1
    );
}

#[tokio::test]
async fn only_connect_is_accepted() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;

    let res = reqwest::get(format!("http://{}/v1/messages", router.intercept.unwrap()))
        .await
        .unwrap();

    assert_eq!(res.status(), 405);
}

#[tokio::test]
async fn the_tunnel_file_turns_interception_off_without_a_restart() {
    let echo = echo_server().await;
    let origin = format!("http://{echo}");
    let ca = tempfile::tempdir().unwrap();
    let router = router(&origin, &origin, ca.path()).await;
    let proxy = router.intercept.unwrap();

    anthroxy::intercept::switch::set(ca.path(), false).unwrap();
    let mut stream = connect(proxy, "api.anthropic.com:443").await.unwrap();
    assert_eq!(round_trip(&mut stream, b"raw").await, b"raw");

    anthroxy::intercept::switch::set(ca.path(), true).unwrap();
    let mut stream = connect(proxy, "api.anthropic.com:443").await.unwrap();
    stream.write_all(b"not a client hello").await.unwrap();
    let mut back = Vec::new();
    let _ = stream.read_to_end(&mut back).await;
    assert_ne!(back, b"not a client hello", "terminated again, not echoed");
}

#[tokio::test]
async fn turning_interception_off_closes_a_terminated_connection() {
    let origin = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&origin.url(), &origin.url(), ca.path()).await;
    let mut stream = terminated(router.intercept.unwrap(), ca.path()).await;
    stream
        .write_all(b"GET /v1/models HTTP/1.1\r\nhost: api.anthropic.com\r\n\r\n")
        .await
        .unwrap();
    let mut buf = vec![0; 64 * 1024];
    let read = stream.read(&mut buf).await.unwrap();
    assert!(buf[..read].starts_with(b"HTTP/1.1 200"), "served while on");

    anthroxy::intercept::switch::set(ca.path(), false).unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(1..) = stream.read(&mut buf).await {}
    })
    .await;
    assert!(closed.is_ok(), "the kept-alive connection closes");
}

#[tokio::test]
async fn the_response_in_flight_finishes_when_interception_turns_off() {
    let origin = MockUpstream::start(|_: &Received| {
        let parts = futures_util::stream::iter(["first,", "last"]).then(|part| async move {
            if part == "last" {
                tokio::time::sleep(Duration::from_millis(2500)).await;
            }
            Ok::<_, std::io::Error>(part)
        });
        axum::response::Response::builder()
            .status(200)
            .body(axum::body::Body::from_stream(parts))
            .unwrap()
    })
    .await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&origin.url(), &origin.url(), ca.path()).await;
    let mut stream = terminated(router.intercept.unwrap(), ca.path()).await;
    stream
        .write_all(b"GET /v1/models HTTP/1.1\r\nhost: api.anthropic.com\r\n\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    anthroxy::intercept::switch::set(ca.path(), false).unwrap();
    let mut got = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(6), stream.read_to_end(&mut got)).await;
    let got = String::from_utf8_lossy(&got);
    assert!(got.contains("first,") && got.contains("last"), "{got}");
}

#[tokio::test]
async fn a_client_that_rejects_the_certificate_turns_its_host_into_a_tunnel() {
    let echo = echo_server().await;
    let origin = format!("http://{echo}");
    let ca = tempfile::tempdir().unwrap();
    let router = router(&origin, &origin, ca.path()).await;
    let proxy = router.intercept.unwrap();
    let distrusting = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{proxy}")).unwrap())
        .build()
        .unwrap();

    distrusting
        .get("https://api.anthropic.com/api/hello")
        .send()
        .await
        .expect_err("the router's leaf is not trusted");

    let mut stream = connect(proxy, "api.anthropic.com:443").await.unwrap();
    assert_eq!(round_trip(&mut stream, b"raw").await, b"raw");
    let mut stream = connect(proxy, "claude.ai:443").await.unwrap();
    stream.write_all(b"not a client hello").await.unwrap();
    let mut back = Vec::new();
    let _ = stream.read_to_end(&mut back).await;
    assert_ne!(
        back, b"not a client hello",
        "the other host is still terminated"
    );
}

#[tokio::test]
async fn a_missing_ca_stops_the_router_from_starting() {
    let ca = tempfile::tempdir().unwrap();
    let text = config_with_backend(
        "http://127.0.0.1:9",
        &format!(
            "[intercept]\nlisten = \"127.0.0.1:0\"\nca_dir = \"{}\"\n",
            ca.path().display()
        ),
    );
    let config = anthroxy::config::Config::parse(&text, |_| None).unwrap();

    let error = anthroxy::server::Server::bind(&config).await.err().unwrap();

    assert!(
        error.to_string().contains("anthroxy intercept init"),
        "{error}"
    );
}

#[tokio::test]
async fn an_unreachable_host_is_a_502_in_the_anthropic_format() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;

    let res = client(&router, ca.path())
        .get("https://api.anthropic.com/api/oauth/profile")
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 502);
    assert!(res.headers().get("x-should-retry").is_none());
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["type"], "error");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("cannot reach api.anthropic.com"),
        "{body}"
    );
}

/// ADR-0030 holds for a request that takes its route here as it does on the
/// main listener.
#[tokio::test]
async fn an_unreachable_backend_of_a_routed_model_tells_the_client_not_to_retry() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;

    let res = api_post(&router, ca.path(), "/v1/messages", &messages_body("fast"))
        .send()
        .await
        .unwrap();

    assert_eq!(res.status(), 502);
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock");
    assert_eq!(res.headers()["x-should-retry"], "false");
}

/// `GET path` on the console with the router token.
async fn console(router: &TestRouter, path: &str) -> reqwest::Response {
    router
        .http
        .get(router.url(path))
        .header(
            "authorization",
            format!("Bearer {}", support::router::TOKEN),
        )
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_console_says_when_there_is_no_intercepting_listener() {
    let backend = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&backend.url(), "")).await;

    let body: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();

    assert_eq!(body, json!({"configured": false}));
}

#[tokio::test]
async fn the_console_reports_what_the_listener_saw() {
    let backend = MockUpstream::start(echo).await;
    let origin =
        MockUpstream::start(
            |received: &Received| match received.path_and_query.as_str() {
                "/api/claude_cli/bootstrap" => {
                    json_response(200, json!({"additional_model_options": []}))
                }
                _ => json_response(200, json!({"from": "origin"})),
            },
        )
        .await;
    let echo = echo_server().await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), &origin.url(), ca.path()).await;
    let client = client(&router, ca.path());
    let send = |path: &str| {
        client
            .get(format!("https://api.anthropic.com{path}"))
            .send()
    };
    send("/api/claude_cli/bootstrap").await.unwrap();
    send("/v1/models").await.unwrap();
    client
        .post("https://api.anthropic.com/v1/messages")
        .json(&messages_body("fast"))
        .send()
        .await
        .unwrap();
    let mut tunnel = connect(router.intercept.unwrap(), &echo.to_string())
        .await
        .unwrap();
    round_trip(&mut tunnel, b"x").await;

    let body: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();

    assert_eq!(body["configured"], true);
    assert_eq!(body["listen"], router.intercept.unwrap().to_string());
    assert_eq!(body["switch"]["on"], true);
    assert_eq!(body["switch"]["refused"], json!([]));
    assert_eq!(body["allow"], json!([]));
    let seen = &body["seen"];
    assert_eq!(seen["connections"]["terminated"]["api.anthropic.com"], 1);
    assert_eq!(seen["connections"]["tunnelled"], 1);
    assert_eq!(seen["requests"]["routed"], 1);
    assert_eq!(seen["requests"]["relayed"]["api.anthropic.com"], 2);
    assert_eq!(seen["lists"]["bootstrap"]["result"], "rewritten");
    assert_eq!(seen["peers"][0]["ip"], "127.0.0.1");
    assert_eq!(seen["peers"][0]["connections"], 2);
    use tokio_rustls::rustls::pki_types::pem::PemObject;
    let pem = std::fs::read(ca.path().join(anthroxy::intercept::ca::CERT_FILE)).unwrap();
    let der = tokio_rustls::rustls::pki_types::CertificateDer::from_pem_slice(&pem).unwrap();
    let digest = ring::digest::digest(&ring::digest::SHA256, &der);
    let hex: Vec<String> = digest.as_ref().iter().map(|b| format!("{b:02X}")).collect();
    assert_eq!(body["ca"]["sha256"], hex.join(":"));
    assert_eq!(body["leaves"][0]["host"], "api.anthropic.com");
    assert!(
        body["settings"]["env"]["HTTPS_PROXY"]
            .as_str()
            .unwrap()
            .starts_with("http://")
    );
}

#[tokio::test]
async fn the_console_turns_interception_off_and_on_and_hands_out_the_ca() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;
    let switch = |on: bool| {
        router
            .http
            .post(router.url("/api/intercept/switch"))
            .header(
                "authorization",
                format!("Bearer {}", support::router::TOKEN),
            )
            .json(&json!({"on": on}))
            .send()
    };

    assert_eq!(switch(false).await.unwrap().status(), 200);
    assert!(!anthroxy::intercept::switch::is_on(ca.path()));
    let body: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["switch"]["on"], false);
    assert_eq!(switch(true).await.unwrap().status(), 200);
    assert!(anthroxy::intercept::switch::is_on(ca.path()));

    let cleared = router
        .http
        .delete(router.url("/api/intercept/refused"))
        .header(
            "authorization",
            format!("Bearer {}", support::router::TOKEN),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), 200);

    let pem = console(&router, "/api/intercept/ca.pem").await;
    assert_eq!(pem.status(), 200);
    assert!(
        pem.headers()["content-disposition"]
            .to_str()
            .unwrap()
            .contains("attachment")
    );
    assert_eq!(
        pem.bytes().await.unwrap().as_ref(),
        std::fs::read(ca.path().join(anthroxy::intercept::ca::CERT_FILE)).unwrap()
    );

    let anonymous = router
        .http
        .get(router.url("/api/intercept"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);
}

#[tokio::test]
async fn the_console_hands_out_the_desktop_script_for_the_running_listener() {
    let ca = tempfile::tempdir().unwrap();
    let router = router_with(
        "context_window = 262144\n",
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        ca.path(),
    )
    .await;
    let listen = router.intercept.unwrap();

    let res = console(&router, "/api/intercept/desktop.ps1").await;
    assert_eq!(res.status(), 200);
    assert_eq!(
        res.headers()["content-disposition"],
        "attachment; filename=\"anthroxy-desktop.ps1\""
    );
    assert_eq!(res.headers()["cache-control"], "no-store");
    let script = res.text().await.unwrap();
    assert!(
        script.contains(&format!("$ProxyUrl = 'http://{listen}'\n")),
        "{script}"
    );
    assert!(
        script.contains("@{ Model = 'smart'; Window = 262144 }"),
        "{script}"
    );
    use tokio_rustls::rustls::pki_types::pem::PemObject;
    let hex = |der: &[u8]| der.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let pem = std::fs::read(ca.path().join(anthroxy::intercept::ca::CERT_FILE)).unwrap();
    let der = tokio_rustls::rustls::pki_types::CertificateDer::from_pem_slice(&pem).unwrap();
    assert!(script.contains(&hex(&der)), "{script}");
    let pem = std::fs::read(ca.path().join(anthroxy::intercept::ca::KEY_FILE)).unwrap();
    let key = tokio_rustls::rustls::pki_types::PrivatePkcs8KeyDer::from_pem_slice(&pem).unwrap();
    assert!(!script.contains(&hex(key.secret_pkcs8_der())), "{script}");
    assert!(!script.contains("PRIVATE KEY"), "{script}");

    let elsewhere = console(&router, "/api/intercept/desktop.ps1?host=192.168.1.21")
        .await
        .text()
        .await
        .unwrap();
    assert!(
        elsewhere.contains(&format!(
            "$ProxyUrl = 'http://192.168.1.21:{}'\n",
            listen.port()
        )),
        "{elsewhere}"
    );

    let anonymous = router
        .http
        .get(router.url("/api/intercept/desktop.ps1"))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);
}

/// `method path` on the console with the router token and `body`.
async fn console_send(
    router: &TestRouter,
    method: reqwest::Method,
    path: &str,
    body: Option<&str>,
) -> reqwest::Response {
    let mut request = router.http.request(method, router.url(path)).header(
        "authorization",
        format!("Bearer {}", support::router::TOKEN),
    );
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_owned());
    }
    request.send().await.unwrap()
}

#[tokio::test]
async fn console_actions_without_a_listener_are_404s() {
    let backend = MockUpstream::start(echo).await;
    let router = TestRouter::start(&config_with_backend(&backend.url(), "")).await;

    for (method, path, body) in [
        (
            reqwest::Method::POST,
            "/api/intercept/switch",
            Some(r#"{"on": false}"#),
        ),
        (reqwest::Method::DELETE, "/api/intercept/refused", None),
        (reqwest::Method::GET, "/api/intercept/ca.pem", None),
        (reqwest::Method::GET, "/api/intercept/desktop.ps1", None),
    ] {
        let res = console_send(&router, method, path, body).await;
        assert_eq!(res.status(), 404, "{path}");
        let error: Value = res.json().await.unwrap();
        assert_eq!(error["error"]["type"], "not_found_error", "{path}");
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("[intercept]")
        );
    }
}

#[tokio::test]
async fn a_switch_body_that_is_not_on_true_or_false_is_a_400() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;

    for body in ["", "not json", r#"{"on": "off"}"#, "{}"] {
        let res = console_send(
            &router,
            reqwest::Method::POST,
            "/api/intercept/switch",
            Some(body),
        )
        .await;
        assert_eq!(res.status(), 400, "{body:?}");
        let error: Value = res.json().await.unwrap();
        assert_eq!(error["error"]["type"], "invalid_request_error", "{body:?}");
    }
    assert!(
        anthroxy::intercept::switch::is_on(ca.path()),
        "nothing changed"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn the_console_says_when_the_switch_or_the_certificate_cannot_be_reached() {
    use std::os::unix::fs::PermissionsExt;
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;
    let mode = |m| std::fs::set_permissions(ca.path(), std::fs::Permissions::from_mode(m)).unwrap();

    mode(0o500);
    let res = console_send(
        &router,
        reqwest::Method::POST,
        "/api/intercept/switch",
        Some(r#"{"on": false}"#),
    )
    .await;
    mode(0o700);
    assert_eq!(res.status(), 500);
    let error: Value = res.json().await.unwrap();
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("cannot change the switch"),
        "{error}"
    );

    std::fs::remove_file(ca.path().join(anthroxy::intercept::ca::CERT_FILE)).unwrap();
    let res = console(&router, "/api/intercept/ca.pem").await;
    assert_eq!(res.status(), 500);
}

#[tokio::test]
async fn the_console_counts_every_outcome() {
    let backend = MockUpstream::start(echo).await;
    let origin =
        MockUpstream::start(
            |received: &Received| match received.path_and_query.as_str() {
                // Already lists every configured model: nothing to add.
                "/api/claude_cli/bootstrap" => json_response(
                    200,
                    json!({"additional_model_options": [{"model": "fast"}, {"model": "smart"}]}),
                ),
                path if path.ends_with("/app_start") => {
                    json_response(503, json!({"error": "down"}))
                }
                _ => json_response(200, json!({})),
            },
        )
        .await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), &origin.url(), ca.path()).await;
    let proxy = router.intercept.unwrap();
    let client = client(&router, ca.path());
    client
        .get("https://api.anthropic.com/api/claude_cli/bootstrap")
        .send()
        .await
        .unwrap();
    client
        .get("https://claude.ai/edge-api/bootstrap/org/app_start")
        .send()
        .await
        .unwrap();
    let plain = reqwest::Client::builder()
        .proxy(reqwest::Proxy::http(format!("http://{proxy}")).unwrap())
        .build()
        .unwrap();
    plain
        .get(format!("{}/plain", origin.url()))
        .send()
        .await
        .unwrap();
    reqwest::get(format!("http://{proxy}/")).await.unwrap();
    let body: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();

    let seen = &body["seen"];
    assert_eq!(seen["connections"]["plain"], 1);
    assert_eq!(seen["connections"]["rejected"], 1);
    assert_eq!(seen["lists"]["bootstrap"]["result"], "unchanged");
    assert_eq!(seen["lists"]["app_start"]["result"], "status");
    assert_eq!(seen["lists"]["app_start"]["status"], 503);
}

/// Asks `api.anthropic.com` through the listener without trusting its CA. The
/// client ends the handshake with an alert.
async fn refuse_the_certificate(router: &TestRouter) {
    let untrusting = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{}", router.intercept.unwrap())).unwrap())
        .tls_built_in_root_certs(true)
        .build()
        .unwrap();
    assert!(
        untrusting
            .get("https://api.anthropic.com/")
            .send()
            .await
            .is_err()
    );
}

/// What `/api/intercept` says of the switch and of failed handshakes.
async fn refusals(router: &TestRouter) -> (Value, Value) {
    let body: Value = console(router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();
    (
        body["switch"]["refused"].clone(),
        body["seen"]["connections"]["handshake_failed"].clone(),
    )
}

#[tokio::test]
async fn a_client_refusing_the_certificate_is_tunnelled_until_it_is_cleared() {
    let backend = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), "http://127.0.0.1:9", ca.path()).await;
    // Trusting too late: a completed handshake with no request is what a
    // client leaves that checks the certificate after the handshake.
    drop(terminated(router.intercept.unwrap(), ca.path()).await);

    refuse_the_certificate(&router).await;

    assert_eq!(
        refusals(&router).await,
        (
            json!([{"host": "api.anthropic.com", "peer": "127.0.0.1"}]),
            json!(1)
        )
    );
    let body = messages_body("smart");
    let ask = || api_post(&router, ca.path(), "/v1/messages", &body).send();
    assert!(ask().await.is_err(), "the host is a tunnel for this client");

    let cleared: Value = console_send(
        &router,
        reqwest::Method::DELETE,
        "/api/intercept/refused",
        None,
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(cleared["refused"], json!([]));
    assert_eq!(ask().await.unwrap().status(), 200);
}

#[tokio::test]
async fn one_program_refusing_the_certificate_leaves_the_sessions_intercepted() {
    let backend = MockUpstream::start(echo).await;
    let ca = tempfile::tempdir().unwrap();
    let router = router(&backend.url(), "http://127.0.0.1:9", ca.path()).await;
    let body = messages_body("smart");
    // Each a client of its own, so on a new connection.
    let ask = || api_post(&router, ca.path(), "/v1/messages", &body).send();
    assert_eq!(ask().await.unwrap().status(), 200);

    refuse_the_certificate(&router).await;

    assert_eq!(refusals(&router).await, (json!([]), json!(1)));
    assert_eq!(ask().await.unwrap().status(), 200);
}

#[tokio::test]
async fn the_console_says_when_intercept_left_the_file() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;
    let without = config_with_backend("http://127.0.0.1:9", "");
    router
        .reload
        .apply(&anthroxy::config::Config::parse(&without, anthroxy::config::process_env).unwrap())
        .unwrap();

    let body: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();

    assert_eq!(body["configured"], true);
    assert_eq!(body["in_file"], false);
    assert_eq!(body["allow"], json!([]));
}

/// An address of this machine that is not loopback: the source the system
/// would use toward a documentation address. Nothing is sent.
fn non_loopback_address() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[tokio::test]
async fn a_peer_outside_the_allow_list_is_refused_until_a_reload_lets_it_in() {
    let Some(own) = non_loopback_address() else {
        panic!("this test needs a non-loopback address on the machine running it");
    };
    let echo = echo_server().await;
    let ca = tempfile::tempdir().unwrap();
    anthroxy::intercept::ca::init(ca.path()).unwrap();
    let with = |allow: &str| {
        config_with_backend(
            "http://127.0.0.1:9",
            &format!(
                "[intercept]\nlisten = \"0.0.0.0:0\"\nca_dir = \"{}\"\nallow = [{allow}]\n",
                ca.path().display()
            ),
        )
    };
    let router = TestRouter::start(&with("\"192.0.2.0/24\"")).await;
    let port = router.intercept.unwrap().port();
    let from_own = || async {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind(std::net::SocketAddr::new(own, 0)).unwrap();
        let mut stream = socket
            .connect(std::net::SocketAddr::new(own, port))
            .await
            .unwrap();
        let target = echo.to_string();
        stream
            .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut head = vec![0; 39];
        let read = stream.read(&mut head).await.unwrap();
        String::from_utf8_lossy(&head[..read]).into_owned()
    };

    assert!(from_own().await.starts_with("HTTP/1.1 403"));
    let body: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(body["seen"]["connections"]["refused"], 1);
    assert_eq!(body["seen"]["peers"][0]["ip"], own.to_string());
    assert_eq!(body["seen"]["peers"][0]["refused"], 1);

    router
        .reload
        .apply(
            &anthroxy::config::Config::parse(
                &with(&format!("\"192.0.2.0/24\", \"{own}/32\"")),
                anthroxy::config::process_env,
            )
            .unwrap(),
        )
        .unwrap();
    assert!(
        from_own().await.starts_with("HTTP/1.1 200"),
        "let in on the next connection"
    );
}

#[tokio::test]
async fn the_console_gives_the_settings_with_the_declared_windows() {
    let ca = tempfile::tempdir().unwrap();
    let router = router_with(
        "context_window = 262144",
        "http://127.0.0.1:9",
        "http://127.0.0.1:9",
        ca.path(),
    )
    .await;

    let body: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();

    assert_eq!(
        body["settings"]["modelSettings"],
        json!({"smart": {"autoCompactWindow": 262144}})
    );
}

#[tokio::test]
async fn the_console_gives_the_launcher_for_each_way_in() {
    let ca = tempfile::tempdir().unwrap();
    let router = router("http://127.0.0.1:9", "http://127.0.0.1:9", ca.path()).await;
    let launcher = |body: &Value| body["launcher"].as_str().unwrap().to_owned();

    let env: Value = console(&router, "/api/env").await.json().await.unwrap();
    let intercept: Value = console(&router, "/api/intercept")
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(
        launcher(&env),
        "anthroxy claude",
        "built in memory: no file to name"
    );
    assert_eq!(launcher(&intercept), "anthroxy claude --intercept");

    router.reload.set_loader(
        "/etc/anthroxy/router.toml".into(),
        std::sync::Arc::new(|| anyhow::bail!("not read here")),
    );
    let env: Value = console(&router, "/api/env").await.json().await.unwrap();
    assert_eq!(
        launcher(&env),
        "anthroxy --config '/etc/anthroxy/router.toml' claude"
    );
}
