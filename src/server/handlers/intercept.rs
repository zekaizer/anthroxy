//! Requests inside an intercepted connection (ADR-0023): a `[[models]]` model
//! takes its route, the two model lists gain the configured models, and
//! everything else is relayed to the host as it came.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::response::Response;
use http::Method;
use http::header::UPGRADE;

use super::proxy;
use crate::activity::Source;
use crate::anthropic;
use crate::intercept::augment::{self, Row};
use crate::intercept::forward::{self, Rewrite};
use crate::intercept::{API_HOST, APP_HOST, Intercepted};
use crate::server::{AppState, RequestId, RouterError, Snapshot};
use crate::text::short;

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
    snapshot: &Snapshot,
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
        && matches!(path, "/v1/messages" | "/v1/messages/count_tokens")
        && anthropic::peek(&body)
            .ok()
            .and_then(|peek| peek.model)
            .is_some_and(|model| snapshot.registry.lookup(&model).is_some())
    {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.to_string());
        let exchange = app.activity.begin(
            request_id.as_str(),
            Source::Client,
            peer,
            parts.method.as_str(),
            path,
            app.cut_signal(),
        );
        let request = Request::from_parts(parts, Body::from(body));
        return Ok(proxy::serve(snapshot, request_id, request, exchange, app.body_timeout).await);
    }

    let list: Option<augment::Augment> = match (host, &parts.method) {
        (API_HOST, &Method::GET) if path == "/api/claude_cli/bootstrap" => Some(augment::bootstrap),
        (APP_HOST, &Method::GET) if is_app_start(path) => Some(augment::app_start),
        _ => None,
    };
    let rewrite = list.map(|list| {
        let rows = Row::from_models(&snapshot.config.models);
        Box::new(move |body: &[u8]| list(body, &rows)) as Rewrite
    });
    let Some(client) = &snapshot.forward else {
        return Err(RouterError::Forward {
            host: host.to_owned(),
            detail: "[intercept] was removed from the configuration; restart the router".to_owned(),
        });
    };
    let origin = crate::intercept::origin(snapshot.config.intercept.as_ref(), host);
    forward::send(client, host, &origin, parts, body, rewrite).await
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
