//! `POST /api/probe`: each backend's credential and model list, from inside
//! the running router.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::extract::State;
use axum::response::Response;
use http::StatusCode;
use serde_json::{Value, json};

use super::{error, live};
use crate::anthropic::ErrorType;
use crate::config::snippet;
use crate::ir::Model;
use crate::routing::Registry;
use crate::server::{AppState, RequestId, Snapshot};
use crate::upstream::probe::{ModelsProbe, probe_all};
use crate::upstream::{HttpClients, RetryPolicy, UpstreamClient};

/// Per backend, like `anthroxy check --timeout`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn probe(
    State(app): State<AppState>,
    Extension(snapshot): Extension<Arc<Snapshot>>,
    request_id: RequestId,
) -> Response {
    let client = match HttpClients::build(
        &snapshot.config.upstream,
        &snapshot.config.backends,
        Some(PROBE_TIMEOUT),
        snapshot
            .registry
            .backends()
            .map(|backend| backend.dialect.headers.transport),
    ) {
        Ok(clients) => UpstreamClient::new(clients, RetryPolicy::never()),
        Err(problem) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorType::ApiError,
                &problem.to_string(),
                &request_id,
            );
        }
    };
    let backends: Vec<_> = snapshot.registry.backends().collect();
    let probes = probe_all(&client, backends.iter().map(|b| b.as_ref())).await;
    let mut listed = HashMap::new();
    let mut reports = Vec::new();
    for (backend, probe) in backends.iter().zip(probes) {
        let request_headers = &probe.request_headers;
        let credential = match &probe.credential {
            Ok(text) => json!({"ok": true, "text": text}),
            Err(problem) => json!({"ok": false, "text": problem.to_string()}),
        };
        let models = match probe.models {
            None => Value::Null,
            Some(ModelsProbe::Failed(problem)) => json!({"error": problem.to_string()}),
            Some(ModelsProbe::Skipped { reason }) => json!({"skipped": reason}),
            Some(ModelsProbe::Answered {
                status,
                latency,
                models,
                detail,
                headers,
            }) => {
                let rows: Vec<Value> = models
                    .iter()
                    .map(|model| {
                        let configured: Vec<&str> = snapshot
                            .registry
                            .routes()
                            .iter()
                            .filter(|r| {
                                r.backend.name == backend.name && r.upstream_model == model.id
                            })
                            .map(|r| r.id.as_str())
                            .collect();
                        json!({
                            "id": model.id,
                            "context_length": model.context_window,
                            "configured_as": configured,
                            "snippet": snippet::model_block(&backend.name, &model.id, model.context_window),
                        })
                    })
                    .collect();
                listed.insert(backend.name.clone(), models);
                let headers: Vec<Value> = headers
                    .iter()
                    .map(|(name, value)| json!({"name": name, "value": value}))
                    .collect();
                json!({
                    "status": status,
                    "latency_ms": latency.as_millis() as u64,
                    "headers": headers,
                    "detail": detail,
                    "listed": rows,
                })
            }
        };
        reports.push(json!({
            "name": backend.name,
            "kind": backend.kind,
            "url": backend.shown_url(),
            "proxy": snapshot
                .config
                .backends
                .get(&backend.name)
                .and_then(|config| config.proxy.as_deref())
                .map(crate::config::view::redacted_url),
            "credential": credential,
            "request": {"method": "GET", "path": backend.models_path, "headers": request_headers},
            "models": models,
        }));
    }
    let max_context = max_context_tokens(&listed, &snapshot.registry);
    app.set_probed(listed);
    live(&json!({
        "at": jiff::Timestamp::now(),
        "backends": reports,
        "max_context_tokens": max_context,
    }))
}

/// The smallest context window among configured models whose backend listed
/// one: the value Claude Code needs so it compacts in time for every model a
/// session may switch to.
pub fn max_context_tokens(
    listed: &HashMap<String, Vec<Model>>,
    registry: &Registry,
) -> Option<u64> {
    registry
        .routes()
        .iter()
        .filter_map(|route| {
            listed
                .get(&route.backend.name)?
                .iter()
                .find(|model| model.id == route.upstream_model)?
                .context_window
        })
        .min()
}
