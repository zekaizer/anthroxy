//! `GET /api/env`: Claude Code's variables for the address the browser used
//! to reach the router, which is the address the Windows host can use too.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{ConnectInfo, State};
use axum::response::Response;
use http::header::HOST;
use http::{HeaderMap, StatusCode};
use serde_json::json;

use super::{error, live};
use crate::anthropic::ErrorType;
use crate::config::client_env::{self, EnvFormat};
use crate::server::{AppState, RequestId, Snapshot};

pub async fn env(
    State(app): State<AppState>,
    Extension(snapshot): Extension<Arc<Snapshot>>,
    ConnectInfo(viewer): ConnectInfo<SocketAddr>,
    request_id: RequestId,
    headers: HeaderMap,
) -> Response {
    let config = &snapshot.config;
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .filter(|host| plain_host(host))
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let host = client_env::host(config, None);
            format!("{host}:{}", config.server.listen.port())
        });
    let base_url = format!("http://{host}");
    let vars = match client_env::vars(config, &base_url) {
        Ok(vars) => vars,
        Err(problem) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorType::ApiError,
                &problem.to_string(),
                &request_id,
            );
        }
    };
    live(&json!({
        "base_url": base_url,
        "launcher": client_env::launcher(app.config_path().as_deref(), false),
        "viewer": viewer.to_string(),
        "largest_context_window": client_env::largest_window(config),
        "sh": client_env::render(&vars, EnvFormat::Sh, false),
        "powershell": client_env::render(&vars, EnvFormat::Powershell, false),
        "json": client_env::render(&vars, EnvFormat::Json, false),
    }))
}

/// A host and optional port, nothing a shell snippet should carry.
fn plain_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}
