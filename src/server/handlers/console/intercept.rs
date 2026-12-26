//! The intercepting listener (ADR-0023) as the console sees it: its
//! configuration, what it saw, its switch, its CA's certificate, and the script
//! that sets up the desktop app on Windows.

use std::sync::Arc;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use http::StatusCode;
use http::header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{error, live};
use crate::anthropic::ErrorType;
use crate::config::client_env::{self, ClientEnv};
use crate::intercept::Runtime;
use crate::intercept::ca::CERT_FILE;
use crate::intercept::desktop;
use crate::server::{AppState, RequestId, Snapshot};
use crate::text::short;

/// `GET /api/intercept`: `{"configured": false}` without a listener.
pub async fn intercept(
    State(app): State<AppState>,
    Extension(snapshot): Extension<Arc<Snapshot>>,
) -> Response {
    let Some(runtime) = &app.intercept else {
        return live(&json!({"configured": false}));
    };
    let config = snapshot.config.intercept.as_ref();
    let settings = ClientEnv::intercept(&snapshot.config).map(|env| env.settings());
    live(&json!({
        "configured": true,
        "listen": runtime.listen.to_string(),
        // `[intercept]` gone from the file still leaves the listener running
        // until a restart.
        "in_file": config.is_some(),
        "allow": config
            .map(|intercept| intercept.allow.iter().map(ToString::to_string).collect::<Vec<_>>())
            .unwrap_or_default(),
        "origins": config.map(|intercept| &intercept.origins),
        "switch": switch_state(runtime),
        "ca": {
            "dir": runtime.ca_dir.display().to_string(),
            "cert": runtime.ca_dir.join(CERT_FILE).display().to_string(),
            "sha256": runtime.authority.fingerprint(),
        },
        "leaves": runtime.authority.leaves(),
        "seen": runtime.monitor.seen(),
        "settings": settings,
        "launcher": client_env::launcher(app.config_path().as_deref(), true),
    }))
}

fn switch_state(runtime: &Runtime) -> Value {
    json!({
        "on": runtime.switch.on(),
        "refused": runtime.switch.refused_clients(),
    })
}

#[derive(Deserialize)]
pub struct SwitchTo {
    on: bool,
}

/// `POST /api/intercept/switch` `{"on": bool}`: what `anthroxy intercept
/// on|off` does.
pub async fn switch(State(app): State<AppState>, request_id: RequestId, body: Bytes) -> Response {
    let Some(runtime) = &app.intercept else {
        return not_configured(&request_id);
    };
    let Ok(to) = serde_json::from_slice::<SwitchTo>(&body) else {
        return error(
            StatusCode::BAD_REQUEST,
            ErrorType::InvalidRequestError,
            r#"expected {"on": true|false}"#,
            &request_id,
        );
    };
    match runtime.switch.set(to.on) {
        Ok(()) => {
            tracing::info!(
                on = to.on,
                "the console turned interception {}",
                if to.on { "on" } else { "off" }
            );
            live(&switch_state(runtime))
        }
        Err(failure) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorType::ApiError,
            &format!(
                "cannot change the switch in {}: {}",
                short(&runtime.ca_dir.display().to_string()),
                failure
            ),
            &request_id,
        ),
    }
}

/// `DELETE /api/intercept/refused`: the clients that refused the leaf have
/// their hosts terminated again.
pub async fn clear_refused(State(app): State<AppState>, request_id: RequestId) -> Response {
    let Some(runtime) = &app.intercept else {
        return not_configured(&request_id);
    };
    runtime.switch.clear_refused();
    live(&switch_state(runtime))
}

/// `GET /api/intercept/ca.pem`: the certificate clients are told to trust.
pub async fn certificate(State(app): State<AppState>, request_id: RequestId) -> Response {
    let Some(runtime) = &app.intercept else {
        return not_configured(&request_id);
    };
    let path = runtime.ca_dir.join(CERT_FILE);
    match tokio::fs::read(&path).await {
        Ok(pem) => (
            [
                (CONTENT_TYPE, "application/x-pem-file"),
                (
                    CONTENT_DISPOSITION,
                    "attachment; filename=\"anthroxy-intercept-ca.pem\"",
                ),
                (CACHE_CONTROL, "no-store"),
            ],
            pem,
        )
            .into_response(),
        Err(failure) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorType::ApiError,
            &format!(
                "cannot read {}: {failure}",
                short(&path.display().to_string())
            ),
            &request_id,
        ),
    }
}

#[derive(Deserialize)]
pub struct DesktopQuery {
    host: Option<String>,
}

/// `GET /api/intercept/desktop.ps1?host=H`: what `anthroxy intercept
/// desktop-script --host H` prints, for the listener that is running.
pub async fn desktop_script(
    State(app): State<AppState>,
    Extension(snapshot): Extension<Arc<Snapshot>>,
    request_id: RequestId,
    Query(query): Query<DesktopQuery>,
) -> Response {
    let Some(runtime) = &app.intercept else {
        return not_configured(&request_id);
    };
    let script = desktop::script(
        &snapshot.config,
        runtime.listen,
        query.host.as_deref(),
        runtime.authority.certificate(),
    );
    (
        [
            (CONTENT_TYPE, "text/plain; charset=utf-8".to_owned()),
            (
                CONTENT_DISPOSITION,
                format!("attachment; filename=\"{}\"", desktop::FILE_NAME),
            ),
            (CACHE_CONTROL, "no-store".to_owned()),
        ],
        script,
    )
        .into_response()
}

fn not_configured(request_id: &RequestId) -> Response {
    error(
        StatusCode::NOT_FOUND,
        ErrorType::NotFoundError,
        "this router has no intercepting listener; add [intercept] and restart",
        request_id,
    )
}
