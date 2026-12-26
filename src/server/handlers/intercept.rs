//! Requests inside an intercepted connection (ADR-0023): a `[[models]]` model
//! takes its route on every path under `/v1/messages`, the two model lists gain
//! the configured models, and everything else is relayed to the host as it came.

use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::Response;
use http::Method;
use http::header::UPGRADE;

use super::proxy;
use crate::anthropic;
use crate::intercept::augment::{self, Row};
use crate::intercept::forward;
use crate::intercept::monitor::ListResult;
use crate::intercept::{API_HOST, APP_HOST, Intercepted};
use crate::server::{AppState, RequestId, RouterError, Snapshot};
use crate::text::short;
use crate::upstream::Transport;

pub async fn handle(
    State(app): State<AppState>,
    Extension(snapshot): Extension<Arc<Snapshot>>,
    Extension(Intercepted(host)): Extension<Intercepted>,
    request_id: RequestId,
    request: Request,
) -> Response {
    match serve(&app, &snapshot, host, &request_id, request).await {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!(host, error = %error, status = error.status().as_u16(), "intercepted request failed in router");
            error.into_response(&request_id)
        }
    }
}

async fn serve(
    app: &AppState,
    snapshot: &Arc<Snapshot>,
    host: &'static str,
    request_id: &RequestId,
    request: Request,
) -> Result<Response, RouterError> {
    if request.headers().contains_key(UPGRADE) {
        tracing::warn!(host, path = %short(request.uri().path()), "refused a protocol upgrade");
        return Err(RouterError::Upgrade);
    }
    let (parts, body) = request.into_parts();
    let body = tokio::time::timeout(
        app.body_timeout,
        proxy::read_body(body, snapshot.max_body_bytes),
    )
    .await
    .map_err(|_| RouterError::BodyTimeout(app.body_timeout))??;
    let path = parts.uri.path();

    if host == API_HOST
        && parts.method == Method::POST
        && (path == "/v1/messages" || path.starts_with("/v1/messages/"))
        && anthropic::peek(&body)
            .ok()
            .and_then(|peek| peek.model)
            .is_some_and(|model| snapshot.registry.lookup(&model).is_some())
    {
        if let Some(runtime) = &app.intercept {
            runtime.monitor.routed();
        }
        let request = Request::from_parts(parts, Body::from(body));
        return Ok(proxy::proxy(
            State(app.clone()),
            Extension(snapshot.clone()),
            request_id.clone(),
            request,
        )
        .await);
    }

    let list: Option<(&'static str, augment::Augment)> = match (host, &parts.method) {
        (API_HOST, &Method::GET) if path == "/api/claude_cli/bootstrap" => {
            Some(("bootstrap", augment::bootstrap))
        }
        (APP_HOST, &Method::GET) if is_app_start(path) => Some(("app_start", augment::app_start)),
        _ => None,
    };
    let monitor = app.intercept.as_ref().map(|runtime| &runtime.monitor);
    if let Some(monitor) = monitor {
        monitor.relayed(host);
    }
    let rewrite = list.map(|(name, list)| {
        let rows = Row::from_models(&snapshot.config.models);
        move |body: &[u8]| {
            let rewritten = list(body, &rows);
            if let Some(monitor) = monitor {
                monitor.list(
                    name,
                    match &rewritten {
                        Some((_, added)) => ListResult::Rewritten { added: *added },
                        None => ListResult::Unchanged,
                    },
                );
            }
            rewritten.map(|(body, _)| body)
        }
    });
    let client = snapshot.upstream.http(Transport::default());
    let origin = crate::intercept::origin(snapshot.config.intercept.as_ref(), host);
    let response = forward::send(client, host, &origin, parts, body, rewrite).await?;
    if let (Some(monitor), Some((name, _))) = (monitor, list)
        && response.status() != http::StatusCode::OK
    {
        let status = response.status().as_u16();
        monitor.list(name, ListResult::Status { status });
    }
    Ok(response)
}

/// `/edge-api/bootstrap/<org>/app_start`.
fn is_app_start(path: &str) -> bool {
    path.strip_prefix("/edge-api/bootstrap/")
        .and_then(|rest| rest.strip_suffix("/app_start"))
        .is_some_and(|org| !org.is_empty() && !org.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_start_is_one_organisation_deep() {
        assert!(is_app_start("/edge-api/bootstrap/0b1c-org/app_start"));
        for path in [
            "/edge-api/bootstrap//app_start",
            "/edge-api/bootstrap/a/b/app_start",
            "/edge-api/bootstrap/a/app_start/x",
            "/api/bootstrap/a/app_start",
        ] {
            assert!(!is_app_start(path), "{path}");
        }
    }
}
