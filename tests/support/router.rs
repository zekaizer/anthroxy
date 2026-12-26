use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anthroxy::config::{Config, process_env};
use anthroxy::server::{AppState, Server};
use serde_json::{Value, json};

pub const TOKEN: &str = "router-test-token";

/// A router serving `config` on an ephemeral loopback port.
pub struct TestRouter {
    pub addr: SocketAddr,
    /// The intercepting listener, when the configuration has one.
    pub intercept: Option<SocketAddr>,
    pub http: reqwest::Client,
    pub reload: AppState,
    /// Where statistics go: a temporary directory unless the configuration
    /// has a `[stats]` table of its own.
    pub stats_dir: PathBuf,
    _state: tempfile::TempDir,
    _task: tokio::task::JoinHandle<()>,
}

impl TestRouter {
    pub async fn start(config_toml: &str) -> Self {
        let config = Config::parse(config_toml, process_env).expect("valid test config");
        Self::serve(config, config_toml.contains("[stats]")).await
    }

    /// A router serving the configuration file at `path`, with the presets
    /// beside it.
    pub async fn start_at(path: &Path) -> Self {
        let config = Config::load(path).expect("valid test config");
        Self::serve(config, false).await
    }

    async fn serve(mut config: Config, own_stats: bool) -> Self {
        let state = tempfile::tempdir().unwrap();
        if !own_stats {
            config.stats.dir = state.path().join("stats");
        }
        let stats_dir = config.stats.dir.clone();
        let server = Server::bind(&config).await.expect("server binds");
        let addr = server.local_addr();
        let intercept = server.intercept_addr();
        let reload = server.state();
        let task = tokio::spawn(async move {
            server
                .serve(std::future::pending::<()>(), Duration::ZERO)
                .await;
        });
        Self {
            addr,
            intercept,
            http: reqwest::Client::new(),
            reload,
            stats_dir,
            _state: state,
            _task: task,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    /// Authenticated POST of a JSON body to `path`.
    pub fn post(&self, path: &str, body: &Value) -> reqwest::RequestBuilder {
        self.http
            .post(self.url(path))
            .header("x-api-key", TOKEN)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .body(body.to_string())
    }

    pub fn get(&self, path: &str) -> reqwest::RequestBuilder {
        self.http.get(self.url(path)).header("x-api-key", TOKEN)
    }
}

/// A `/v1/messages` body naming `model`, with fields the router must relay
/// untouched.
pub fn messages_body(model: &str) -> Value {
    json!({
        "model": model,
        "max_tokens": 16,
        "messages": [{"role": "user", "content": "hi"}],
        "metadata": {"user_id": "u1"},
        "future_field": {"nested": [1, 2, 3]}
    })
}

/// A [`messages_body`] whose conversation holds an image a tool returned.
pub fn image_body(model: &str) -> Value {
    let mut body = messages_body(model);
    body["messages"] = json!([
        {"role": "user", "content": "look at shot.png"},
        {"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "shot.png"}}
        ]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": [
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}
        ]}]}
    ]);
    body
}

/// A [`messages_body`] that offers tools the ways Claude Code 2.1.358 does:
/// two from the start, one held back until a system message adds it, and one
/// that message defines.
pub fn tools_body(model: &str) -> Value {
    let schema = json!({"type": "object", "properties": {}});
    let mut body = messages_body(model);
    body["tools"] = json!([
        {"name": "Read", "input_schema": schema},
        {"name": "Workflow", "input_schema": schema},
        {"name": "mcp__browser__click", "input_schema": schema, "defer_loading": true}
    ]);
    body["messages"] = json!([
        {"role": "user", "content": [{"type": "text", "text": "hi"}]},
        {"role": "system", "content": [
            {"type": "text", "text": "# Environment"},
            {"type": "tool_addition", "tool": {"type": "tool_reference", "name": "mcp__browser__click"}},
            {"type": "tool_addition", "tool": {"type": "tool_definition", "definition": {
                "name": "mcp__browser__open", "input_schema": schema
            }}}
        ]}
    ]);
    body
}

/// Sends `body` once as a Claude Code that knows a model's refusal of images
/// and once as one that does not, and checks that each is refused in the words
/// it acts on (ADR-0026). `case` names the backend's answer in a failure.
pub async fn assert_images_refused(router: &TestRouter, body: &Value, case: &str) {
    let model = body["model"].as_str().unwrap();
    for (agent, message) in [
        (
            "claude-cli/2.1.354 (external, cli)",
            format!("{model} does not support image input."),
        ),
        (
            "claude-cli/2.1.353 (external, cli)",
            "Could not process image".to_owned(),
        ),
    ] {
        let request = router
            .post("/v1/messages?beta=true", body)
            .header("user-agent", agent);
        let document = refusal(request, &format!("{case}, {agent}")).await;
        assert_eq!(document["error"]["message"], message, "{case}, {agent}");
    }
}

/// A [`messages_body`] that continues a message thread as Claude Code sends a
/// tool step: the tool result alone, and no `tools`.
pub fn thread_body(model: &str) -> Value {
    let mut body = messages_body(model);
    body["thread"] = json!({"type": "continue", "previous_message_id": "msg_01"});
    body["messages"] = json!([{"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": "toolu_1", "content": "the note says banana"}
    ]}]);
    body
}

/// Sends `request` and checks that its thread is refused the way the API
/// refuses one for a model that keeps none, in the code Claude Code acts on
/// (ADR-0027). `case` names the request in a failure.
pub async fn assert_thread_refused(request: reqwest::RequestBuilder, model: &str, case: &str) {
    let document = refusal(request, case).await;
    assert_eq!(
        document["error"]["details"]["error_code"], "thread_unsupported_request",
        "{case}: {document}"
    );
    let message = document["error"]["message"].as_str().unwrap();
    assert!(message.contains(model), "{case}: {message}");
}

/// The error document of `request`, which the router must refuse as one not to
/// be sent again unchanged.
async fn refusal(request: reqwest::RequestBuilder, case: &str) -> Value {
    let res = request.send().await.unwrap();
    assert_eq!(res.status(), 400, "{case}");
    assert_eq!(res.headers()["x-should-retry"], "false", "{case}");
    assert_eq!(res.headers()["x-anthroxy-backend"], "mock", "{case}");
    assert_eq!(res.headers()["content-type"], "application/json", "{case}");
    let document: Value = res.json().await.unwrap();
    assert_eq!(document["error"]["type"], "invalid_request_error", "{case}");
    document
}

/// `data[].id` of a model list.
pub fn model_ids(list: &Value) -> Vec<String> {
    list["data"]
        .as_array()
        .expect("a model list")
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Configuration with one static-credential backend and two models.
pub fn config_with_backend(backend_url: &str, extra: &str) -> String {
    format!(
        r#"
[server]
listen = "127.0.0.1:0"
token = "{TOKEN}"

[backends.mock]
url = "{backend_url}"
credential = {{ kind = "static", value = "backend-secret-key" }}
anthropic_beta = ["oauth-2025-04-20"]

[[models]]
id = "fast"
backend = "mock"
upstream_model = "mock-fast-v1"
display_name = "Fast Mock"
aliases = ["claude-haiku-4-5"]

[[models]]
id = "smart"
backend = "mock"
{extra}
"#
    )
}
