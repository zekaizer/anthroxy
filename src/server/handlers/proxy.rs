//! `POST /v1/messages` (and siblings): route by `model`, forward, relay.

/// Claude Code names the conversation a request belongs to in this header.
pub(crate) const SESSION_ID: &str = "x-claude-code-session-id";

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::Extension;
use axum::body::{Body, HttpBody};
use axum::extract::{ConnectInfo, Request, State};
use axum::response::Response;
use bytes::Bytes;
use http::HeaderValue;
use http::header::{CONTENT_TYPE, USER_AGENT};
use http_body_util::LengthLimitError;

use crate::activity::hints::{self, UpstreamFailure};
use crate::activity::{BodyFailure, ERROR_BODY_BYTES, Exchange, Source};
use crate::anthropic;
use crate::config::BackendKind;
use crate::config::view::REDACTED;
use crate::observability::{Recorder, RequestRecord};
use crate::routing::Routed;
use crate::server::buffered::read_all;
use crate::server::handlers::openai;
use crate::server::ping::{PING_INTERVAL, Pings};
use crate::server::relay::{Relay, RelayOutcome};
use crate::server::{AppState, RequestId, RouterError, Snapshot};
use crate::stats::StatsRecord;
use crate::text::short;
use crate::translate::{self, ReplyBody};
use crate::upstream::{
    Origin, SecretView, UpstreamError, UpstreamRequest, X_ROUTER_BACKEND, X_ROUTER_MODEL,
    X_ROUTER_UPSTREAM_MODEL, dropped_headers, header_value, is_event_stream, response_headers,
    sent_headers, upstream_headers,
};

pub async fn proxy(
    State(app): State<AppState>,
    Extension(snapshot): Extension<Arc<Snapshot>>,
    request_id: RequestId,
    request: Request,
) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.to_string());
    let exchange = app.activity.begin(
        request_id.as_str(),
        Source::Client,
        peer,
        request.method().as_str(),
        request.uri().path(),
        app.cut_signal(),
    );
    serve(&snapshot, &request_id, request, exchange, app.body_timeout).await
}

/// Routes, forwards and relays `request` on `snapshot`, reporting to
/// `exchange`; a `/v1/messages` exchange also goes to the statistics.
pub async fn serve(
    snapshot: &Snapshot,
    request_id: &RequestId,
    request: Request,
    mut exchange: Exchange,
    body_timeout: std::time::Duration,
) -> Response {
    if request.uri().path() == "/v1/messages"
        && let Some(log) = snapshot.stats.clone()
    {
        exchange.on_finish(move |view| {
            if let Some(record) = StatsRecord::from_view(view) {
                log.append(record);
            }
        });
    }
    let cut = exchange.cut_signal();
    let failure = exchange.failure();
    let mut exchange = Some(exchange);
    match handle(
        snapshot,
        request_id,
        request,
        &mut exchange,
        cut,
        failure,
        body_timeout,
    )
    .await
    {
        Ok(response) => response,
        Err(error) => {
            let status = error.status().as_u16();
            let text = error.to_string();
            // Claude Code sends the turn again without `thread` (ADR-0027).
            let resend = matches!(
                error,
                RouterError::Refused {
                    code: Some(anthropic::THREAD_UNSUPPORTED),
                    ..
                }
            );
            let response = error.into_response(request_id);
            if let Some(bytes) = response.body().size_hint().exact() {
                note(&exchange, |e| e.answer_size(bytes));
            }
            if resend {
                tracing::info!(reason = %text, status, "asked the client to resend without a thread");
                if let Some(exchange) = exchange {
                    exchange.ask_to_resend(status, text);
                }
            } else {
                tracing::warn!(error = %text, status, "request failed in router");
                if let Some(exchange) = exchange {
                    exchange.fail(status, text);
                }
            }
            response
        }
    }
}

/// `exchange` stays in place until a response body takes it; an error return
/// leaves it for the caller to fail. `cut` goes to the recorder and the relay,
/// `failure` to the relay.
async fn handle(
    state: &Snapshot,
    request_id: &RequestId,
    request: Request,
    exchange: &mut Option<Exchange>,
    cut: tokio::sync::watch::Receiver<bool>,
    failure: BodyFailure,
    body_timeout: std::time::Duration,
) -> Result<Response, RouterError> {
    let started = Instant::now();
    let (parts, body) = request.into_parts();
    let body = tokio::time::timeout(body_timeout, read_body(body, state.max_body_bytes))
        .await
        .map_err(|_| RouterError::BodyTimeout(body_timeout))??;
    note(exchange, |e| e.arrived(body.len()));

    let peek = anthropic::peek(&body)?;
    // Read from the client's body, before any rewrite or translation.
    let summary = anthropic::summarize(&body);
    let requested_model = peek.model.expect("peek guarantees a model");
    note(exchange, |e| {
        e.requested(&requested_model, peek.stream, peek.effort.as_deref());
        e.turn(&summary);
        e.asked(anthropic::params(&body));
        e.client(&parts.headers);
    });
    if let Some(session) = parts
        .headers
        .get(SESSION_ID)
        .and_then(|value| value.to_str().ok())
        .filter(|id| !id.is_empty())
    {
        note(exchange, |e| e.session(session));
    }
    let occupied = |id: &str| state.registry.lookup(id).is_some();
    let mut live_route = None;
    if state.registry.lookup(&requested_model).is_none() {
        for live in &state.live {
            if let Some(route) = live
                .lookup(&requested_model, &state.upstream, &parts.headers, occupied)
                .await
            {
                live_route = Some(route);
                break;
            }
        }
    }
    let routed = if let Some(resolution) = state.registry.lookup(&requested_model) {
        Routed::Config(resolution)
    } else if let Some(route) = live_route {
        Routed::Live(route)
    } else {
        match state.registry.resolve(&requested_model) {
            Some(resolution) => Routed::Config(resolution),
            None => {
                note(exchange, |e| {
                    e.unrouted(
                        &requested_model,
                        hints::unknown_model(&requested_model, state.registry.routes()),
                    )
                });
                return Err(RouterError::unknown_model(
                    &requested_model,
                    &state.registry,
                ));
            }
        }
    };
    let route = routed.route();
    let matched = routed.matched();
    let backend = &route.backend;
    note(exchange, |e| {
        e.routed(
            &requested_model,
            matched,
            &route.id,
            &backend.name,
            backend.kind,
            &route.upstream_model,
        )
    });
    let span = tracing::Span::current();
    span.record("model", route.id.as_str());
    span.record("backend", backend.name.as_str());
    tracing::info!(
        // Whatever the client sent: `routing.default_model` routes a name the
        // model table never saw, so the log takes it escaped and cut.
        requested_model = %short(&requested_model),
        matched = ?matched,
        upstream_model = %route.upstream_model,
        stream = peek.stream,
        body_bytes = body.len(),
        "routed"
    );
    // Not for passthrough - its origin may keep threads (ADR-0027).
    let threaded = peek.thread || parts.uri.path().starts_with("/v1/messages/threads");
    if threaded && backend.kind != BackendKind::Passthrough {
        return Err(RouterError::Refused {
            backend: backend.name.clone(),
            reason: format!(
                "the request belongs to a message thread and `{}` keeps no thread state; the client was told to send the whole conversation",
                route.id
            ),
            message: format!(
                "{} keeps no thread state; send the whole conversation to /v1/messages without `thread`",
                short(&requested_model)
            ),
            code: Some(anthropic::THREAD_UNSUPPORTED),
        });
    }
    let user_agent = parts.headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let images_refused = anthropic::images_refused(&requested_model, user_agent);
    if !route.images && parts.uri.path() == "/v1/messages" && anthropic::carries_image(&body) {
        return Err(RouterError::Refused {
            backend: backend.name.clone(),
            reason: format!(
                "the request carries an image and `{}` is declared `images = false`; the client was told to send it without images",
                route.id
            ),
            message: images_refused,
            code: None,
        });
    }
    let target = route.target();
    let body_rules = &route.dialect.body;
    let set_fields = body_rules.set_fields.resolve(&parts.headers);
    // The translated body names the upstream model itself and takes
    // `set_fields` once it is written; only a relayed body needs either here.
    let anthropic_kind = backend.kind == BackendKind::Anthropic;
    let body = if backend.kind == BackendKind::Passthrough {
        body
    } else {
        let rename = (anthropic_kind && requested_model != route.upstream_model)
            .then_some(route.upstream_model.as_str());
        let relayed_fields: &[_] = if anthropic_kind { &set_fields } else { &[] };
        match anthropic::rewrite(
            &body,
            rename,
            &backend.drop_fields,
            &route.drop_tools,
            relayed_fields,
            anthropic_kind,
        )? {
            Some(rewritten) => Bytes::from(rewritten),
            None => body,
        }
    };

    let client_path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let (path_and_query, body) = match backend.kind {
        BackendKind::Anthropic | BackendKind::Passthrough => (client_path, body),
        BackendKind::OpenAi => openai::prepare(
            &body,
            client_path,
            &backend.name,
            &route.upstream_model,
            body_rules,
            &set_fields,
        )?,
    };
    let headers = upstream_headers(&parts.headers, target);
    let recorder = state.body_log.as_ref().map(|log| {
        let record = request_record(
            request_id,
            &parts.method,
            path_and_query,
            &headers,
            &parts.headers,
            &body,
            &requested_model,
            route,
            peek.stream,
            summary,
        );
        log.begin(record, &body, started, cut.clone())
    });
    if let Some(recorder) = &recorder {
        note(exchange, |e| e.recording(recorder.entry()));
    }
    let upstream = match state
        .upstream
        .send(UpstreamRequest {
            target,
            method: parts.method.clone(),
            path_and_query,
            headers,
            body,
            stream: peek.stream,
            origin: Origin {
                request_id: Some(request_id.as_str()),
                model: Some(&route.upstream_model),
                client: Some(&parts.headers),
            },
        })
        .await
    {
        Ok(upstream) => upstream,
        Err(error) => {
            if let UpstreamError::Transport { attempts, .. } = &error {
                note(exchange, |e| e.unreachable(*attempts));
            }
            record_failure(recorder, &error);
            return Err(error.into());
        }
    };
    let status = upstream.response.status();
    tracing::info!(
        status = status.as_u16(),
        attempts = upstream.attempts,
        latency_ms = upstream.latency.as_millis() as u64,
        "upstream responded"
    );
    // From arrival, like the other times of the entry and the recording.
    let latency = started.elapsed();
    note(exchange, |e| {
        e.responded(
            status.as_u16(),
            upstream.attempts,
            upstream.credential_refreshed,
            latency,
        )
    });

    let mut recorder = recorder.map(|mut recorder| {
        recorder.response_started(
            status,
            upstream.response.headers(),
            upstream.attempts,
            latency.as_millis() as u64,
        );
        recorder
    });

    if let Some(location) = redirect_target(status, upstream.response.headers()) {
        let error = UpstreamError::Redirected {
            backend: backend.name.clone(),
            status: status.as_u16(),
            location: short(location),
        };
        record_failure(recorder, &error);
        return Err(error.into());
    }

    let mut headers = response_headers(upstream.response.headers());
    if backend.kind != BackendKind::Passthrough {
        headers.insert(X_ROUTER_BACKEND.clone(), header_value(&backend.name));
        headers.insert(X_ROUTER_MODEL.clone(), header_value(&route.id));
        headers.insert(
            X_ROUTER_UPSTREAM_MODEL.clone(),
            header_value(&route.upstream_model),
        );
    }
    let content_type = upstream
        .response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let mut answered = status;
    let body = if status.is_client_error() || status.is_server_error() {
        // Buffered whole, since hints are read from it and it may be reworded (ADR-0020, ADR-0025).
        let raw = read_all(upstream, &backend.name, &mut recorder).await?;
        tracing::warn!(
            status = status.as_u16(),
            bytes = raw.len(),
            "upstream returned an error"
        );
        // Hints are read from the prefix the exchange keeps, so no error body
        // can grow a hint past that.
        let text = String::from_utf8_lossy(&raw[..raw.len().min(ERROR_BODY_BYTES)]);
        let set_paths = body_rules.set_fields.paths();
        let refusal = translate::refusal(backend.kind, status, &raw, request_id.as_str());
        note(exchange, |e| {
            e.upstream_error(
                &raw,
                hints::hints(&UpstreamFailure {
                    backend: &backend.name,
                    kind: backend.kind,
                    upstream_model: &route.upstream_model,
                    drop_fields: &backend.drop_fields,
                    set_fields: &set_paths,
                    status: status.as_u16(),
                    body: &text,
                    reported: refusal.failure.kind,
                }),
            )
        });
        let (bytes, content_type) = match refusal.reply {
            None => (raw, content_type),
            Some(reply) => {
                answered = reply.status;
                if refusal.failure.kind.client_acts() {
                    headers.insert(&anthropic::SHOULD_RETRY, HeaderValue::from_static("false"));
                }
                match reply.body {
                    ReplyBody::AsSent => (raw, content_type),
                    ReplyBody::Reworded(body) => (Bytes::from(body), content_type),
                    ReplyBody::Written(body) => {
                        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                        (Bytes::from(body), Some("application/json".to_owned()))
                    }
                    ReplyBody::ForClient => {
                        let error =
                            RouterError::refused(&backend.name, refusal.failure, &images_refused);
                        if let Some(recorder) = recorder {
                            recorder.refused(Some(&error.to_string()));
                        }
                        return Err(error);
                    }
                }
            }
        };
        let error = exchange.take().and_then(|exchange| {
            exchange.finish_body(answered.as_u16(), &bytes, content_type.as_deref())
        });
        if let Some(recorder) = recorder {
            recorder.refused(error.as_deref());
        }
        Body::from(bytes)
    } else {
        match backend.kind {
            BackendKind::Passthrough => {
                let events = is_event_stream(upstream.response.headers());
                let relay = Relay::new(
                    upstream.bytes_stream(),
                    &backend.name,
                    span,
                    started,
                    recorder,
                    cut,
                    failure,
                );
                match (exchange.take(), events) {
                    (Some(exchange), _) => {
                        Body::from_stream(exchange.track(relay, content_type.as_deref()))
                    }
                    (None, _) => Body::from_stream(relay),
                }
            }
            // ADR-0003: relayed as it arrives.
            BackendKind::Anthropic => {
                if !peek.stream {
                    let raw = read_all(upstream, &backend.name, &mut recorder).await?;
                    tracing::info!(
                        bytes = raw.len(),
                        duration_ms = started.elapsed().as_millis() as u64,
                        "response body complete"
                    );
                    let failure = exchange.take().and_then(|exchange| {
                        exchange.finish_body(status.as_u16(), &raw, content_type.as_deref())
                    });
                    finish_recording(recorder, &RelayOutcome::read(failure));
                    Body::from(raw)
                } else {
                    let events = is_event_stream(upstream.response.headers());
                    let relay = Relay::new(
                        upstream.bytes_stream(),
                        &backend.name,
                        span,
                        started,
                        recorder,
                        cut,
                        failure,
                    );
                    match (exchange.take(), events) {
                        (Some(exchange), true) => Body::from_stream(Pings::new(
                            exchange.track(relay, content_type.as_deref()),
                            PING_INTERVAL,
                        )),
                        (Some(exchange), false) => {
                            Body::from_stream(exchange.track(relay, content_type.as_deref()))
                        }
                        (None, true) => Body::from_stream(Pings::new(relay, PING_INTERVAL)),
                        (None, false) => Body::from_stream(relay),
                    }
                }
            }
            BackendKind::OpenAi => {
                let (overrides, body) = openai::body(
                    upstream,
                    &backend.name,
                    &route.upstream_model,
                    peek.stream,
                    span,
                    started,
                    recorder,
                    exchange,
                    cut,
                    failure,
                    &images_refused,
                )
                .await?;
                headers.extend(overrides);
                body
            }
        }
    };

    let mut response = Response::new(body);
    *response.status_mut() = answered;
    *response.headers_mut() = headers;
    Ok(response)
}

/// Reports to the exchange while it is still in place.
fn note(exchange: &Option<Exchange>, report: impl FnOnce(&Exchange)) {
    if let Some(exchange) = exchange {
        report(exchange);
    }
}

/// Where a redirecting response points. A 3xx without a `Location` is nothing
/// a client can follow, so it is relayed like any other status.
fn redirect_target(status: http::StatusCode, headers: &http::HeaderMap) -> Option<&str> {
    status
        .is_redirection()
        .then(|| headers.get(http::header::LOCATION)?.to_str().ok())
        .flatten()
}

/// Ends the record of an exchange that failed before a body was relayed;
/// without it the entry keeps the shape it had when the request went out.
pub(super) fn record_failure(recorder: Option<Recorder>, error: &impl std::fmt::Display) {
    finish_recording(recorder, &RelayOutcome::UpstreamError(error.to_string()));
}

pub(super) fn finish_recording(recorder: Option<Recorder>, outcome: &RelayOutcome) {
    if let Some(recorder) = recorder {
        recorder.finish(outcome);
    }
}

/// Snapshot for the body log. The recorded header set is every header the
/// backend receives, including the credential and the two the HTTP client
/// adds; no secret is written, so the credential is named but its value is
/// not. A credential re-acquired mid-send (ADR-0015) does not change what is
/// named here.
#[allow(clippy::too_many_arguments)]
fn request_record(
    request_id: &RequestId,
    method: &http::Method,
    path_and_query: &str,
    headers: &http::HeaderMap,
    client_headers: &http::HeaderMap,
    body: &Bytes,
    requested_model: &str,
    route: &crate::routing::Route,
    stream: bool,
    summary: anthropic::RequestSummary,
) -> RequestRecord {
    RequestRecord {
        request_id: request_id.as_str().to_owned(),
        received_at: jiff::Timestamp::now().to_string(),
        method: method.to_string(),
        path: path_and_query.to_owned(),
        requested_model: requested_model.to_owned(),
        model: route.id.clone(),
        upstream_model: route.upstream_model.clone(),
        backend: route.backend.name.clone(),
        stream,
        request_headers: sent_headers(
            route.target(),
            headers,
            route
                .backend
                .credential
                .header()
                .as_ref()
                .map(|header| (header, header.value(REDACTED))),
            body.len(),
            SecretView::Redacted,
        ),
        dropped_headers: dropped_headers(client_headers, route.target()),
        session: client_headers
            .get(SESSION_ID)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
        messages: summary.messages,
        prompt: summary.prompt,
        step: summary.step,
        answers: summary.answers,
    }
}

pub(crate) async fn read_body(body: Body, limit: usize) -> Result<Bytes, RouterError> {
    axum::body::to_bytes(body, limit).await.map_err(|error| {
        let boxed = error.into_inner();
        if boxed.downcast_ref::<LengthLimitError>().is_some() {
            RouterError::BodyTooLarge { limit }
        } else {
            RouterError::BodyRead(boxed.to_string())
        }
    })
}
