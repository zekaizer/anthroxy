//! Everything the router itself answers with, in the Anthropic error shape.

use axum::response::{IntoResponse, Response};
use http::StatusCode;

use super::RequestId;
use crate::anthropic::{DecodeError, ErrorResponse, ErrorType, PeekError};
use crate::ir::Failure;
use crate::routing::Registry;
use crate::text::{cut, short};
use crate::upstream::UpstreamError;

#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    #[error("missing or invalid router token; send it as `x-api-key` or `Authorization: Bearer`")]
    Unauthorized,
    #[error("{}", cut(&.0.to_string(), 200))]
    BadRequest(#[from] PeekError),
    #[error("request body exceeds the router limit of {limit} bytes")]
    BodyTooLarge { limit: usize },
    #[error("cannot read request body: {0}")]
    BodyRead(String),
    #[error("request body did not arrive within {}", humantime::format_duration(*.0))]
    BodyTimeout(std::time::Duration),
    #[error("model `{}` is not served by this router; configured models: {}", short(model), known.join(", "))]
    UnknownModel { model: String, known: Vec<String> },
    #[error("no route for {} {}", short(method), short(path))]
    NoRoute { method: String, path: String },
    #[error(transparent)]
    Upstream(#[from] UpstreamError),
    /// The request cannot be expressed in the backend's API (ADR-0010).
    #[error("request cannot be sent to backend `{backend}`: {source}")]
    Translate {
        backend: String,
        #[source]
        source: DecodeError,
    },
    /// The route exists but the backend's API has no such operation.
    #[error("{path} is not available on backend `{backend}` (kind = \"openai\")")]
    NotOnOpenAi { backend: String, path: String },
    /// A 2xx body the router cannot turn into a Messages response.
    #[error(
        "backend `{backend}` returned a response the router cannot translate: {}",
        cut(detail, 200)
    )]
    BadUpstreamResponse { backend: String, detail: String },
    /// A 2xx body from an `openai` backend that is an error document reporting
    /// a context overflow, answered as an overflow is anywhere else (ADR-0025).
    /// Its text is cut; the response body carries the whole message.
    #[error("{}", cut(&crate::anthropic::encode_error(.failure).error.message, 300))]
    ContextExceeded { backend: String, failure: Failure },
    /// An intercepted request could not be relayed to its host (ADR-0023).
    #[error("cannot reach {host}: {}", cut(detail, 300))]
    Forward { host: String, detail: String },
    /// An intercepted request asked for a protocol upgrade (ADR-0023).
    #[error("the router does not relay protocol upgrades")]
    Upgrade,
    /// A stop ran out of grace with this request in flight.
    #[error("the router is stopping; send the request again")]
    Stopping,
}

impl RouterError {
    pub fn unknown_model(model: impl Into<String>, registry: &Registry) -> Self {
        RouterError::UnknownModel {
            model: model.into(),
            known: registry
                .known_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        }
    }

    pub fn error_type(&self) -> ErrorType {
        match self {
            RouterError::Unauthorized => ErrorType::AuthenticationError,
            RouterError::BadRequest(_)
            | RouterError::BodyRead(_)
            | RouterError::BodyTimeout(_)
            | RouterError::Translate { .. } => ErrorType::InvalidRequestError,
            RouterError::BodyTooLarge { .. } => ErrorType::RequestTooLarge,
            RouterError::ContextExceeded { failure, .. } => ErrorType::from_kind(failure.kind),
            RouterError::UnknownModel { .. }
            | RouterError::NoRoute { .. }
            | RouterError::NotOnOpenAi { .. } => ErrorType::NotFoundError,
            RouterError::Upstream(_)
            | RouterError::BadUpstreamResponse { .. }
            | RouterError::Forward { .. }
            | RouterError::Upgrade
            | RouterError::Stopping => ErrorType::ApiError,
        }
    }

    /// Gateway-level failures answer 502 so the client can tell "the router
    /// could not reach the backend" from a backend's own 500.
    pub fn status(&self) -> StatusCode {
        match self {
            RouterError::Upstream(_)
            | RouterError::BadUpstreamResponse { .. }
            | RouterError::Forward { .. }
            | RouterError::Upgrade => StatusCode::BAD_GATEWAY,
            RouterError::Stopping => StatusCode::SERVICE_UNAVAILABLE,
            RouterError::BodyTimeout(_) => StatusCode::REQUEST_TIMEOUT,
            other => other.error_type().status(),
        }
    }

    /// Backend involved, for the `x-anthroxy-backend` header.
    pub fn backend(&self) -> Option<&str> {
        match self {
            RouterError::Upstream(
                UpstreamError::Credential { backend, .. }
                | UpstreamError::HeaderCommand { backend, .. }
                | UpstreamError::Transport { backend, .. }
                | UpstreamError::Redirected { backend, .. }
                | UpstreamError::Body { backend, .. }
                | UpstreamError::BodyTooLarge { backend, .. }
                | UpstreamError::TimedOut { backend, .. },
            )
            | RouterError::Translate { backend, .. }
            | RouterError::NotOnOpenAi { backend, .. }
            | RouterError::BadUpstreamResponse { backend, .. }
            | RouterError::ContextExceeded { backend, .. } => Some(backend),
            _ => None,
        }
    }

    pub fn into_response(self, request_id: &RequestId) -> Response {
        let status = self.status();
        let message = match &self {
            RouterError::ContextExceeded { failure, .. } => {
                crate::anthropic::encode_error(failure).error.message
            }
            other => other.to_string(),
        };
        let body =
            ErrorResponse::new(self.error_type(), message).with_request_id(request_id.as_str());
        let mut response = (status, axum::Json(body)).into_response();
        if let Some(backend) = self.backend() {
            response.headers_mut().insert(
                crate::upstream::X_ROUTER_BACKEND.clone(),
                crate::upstream::header_value(backend),
            );
        }
        if let RouterError::ContextExceeded { .. } = self {
            response.headers_mut().insert(
                crate::anthropic::SHOULD_RETRY.clone(),
                http::HeaderValue::from_static("false"),
            );
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_context_overflow_document_is_a_400_with_the_sized_wording() {
        use crate::ir::{FailureKind, Overflow};
        let error = RouterError::ContextExceeded {
            backend: "lm".to_owned(),
            failure: Failure::new(
                FailureKind::ContextExceeded(Overflow::Prompt {
                    tokens: 9000,
                    limit: 8192,
                }),
                "request (9000 tokens) exceeds the available context size (8192 tokens)",
            ),
        };
        let response = error.into_response(&RequestId("rtr_1".to_owned()));
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["x-anthroxy-backend"], "lm");
        assert_eq!(response.headers()["x-should-retry"], "false");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert_eq!(
            body["error"]["message"],
            "prompt is too long: 9000 tokens > 8192 maximum (request (9000 tokens) exceeds the available context size (8192 tokens))"
        );
        assert_eq!(body["request_id"], "rtr_1");
    }

    #[tokio::test]
    async fn a_long_overflow_message_is_cut_in_the_text_and_whole_in_the_body() {
        use crate::ir::{FailureKind, Overflow};
        let words = format!("line one\n{}", "w".repeat(3000));
        let error = RouterError::ContextExceeded {
            backend: "lm".to_owned(),
            failure: Failure::new(
                FailureKind::ContextExceeded(Overflow::Unmeasured { limit: None }),
                words.clone(),
            ),
        };
        let text = error.to_string();
        assert!(!text.contains('\n'), "{text}");
        assert!(text.len() < 1000, "{} chars", text.len());
        let response = error.into_response(&RequestId("rtr_1".to_owned()));
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            body["error"]["message"],
            format!("prompt is too long: {words}")
        );
    }

    #[test]
    fn a_long_model_name_does_not_reach_the_message_in_full() {
        let error = RouterError::UnknownModel {
            model: "m".repeat(10_000),
            known: vec!["m".to_owned()],
        };
        assert!(error.to_string().len() < 200, "{}", error.to_string().len());
    }

    #[test]
    fn a_body_that_will_not_parse_does_not_reach_the_message_in_full() {
        let quoted = format!("\"{}\"", "x".repeat(5_000));
        let error = RouterError::BadRequest(PeekError::NotJson(
            serde_json::from_str::<bool>(&quoted).unwrap_err(),
        ));
        let text = error.to_string();
        assert!(text.len() < 300, "{} chars", text.len());
        assert!(text.contains("invalid type: string"), "{text}");
    }

    #[test]
    fn a_long_path_and_method_do_not_reach_the_message_in_full() {
        let error = RouterError::NoRoute {
            method: "X".repeat(4096),
            path: format!("/v1/{}", "a".repeat(4096)),
        };
        assert!(error.to_string().len() < 200, "{}", error.to_string().len());
    }

    #[test]
    fn an_unknown_model_name_cannot_forge_a_log_line() {
        let error = RouterError::UnknownModel {
            model: "ghost\n2026-09-09T00:00:00Z  INFO forged".to_owned(),
            known: vec!["m".to_owned()],
        };
        let text = error.to_string();
        assert!(!text.contains('\n'), "{text}");
        assert!(text.contains("ghost\\n2026"), "{text}");
        assert_eq!(error.status(), StatusCode::NOT_FOUND);
    }
}
