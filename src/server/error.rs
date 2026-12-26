//! Everything the router itself answers with, in the Anthropic error shape.

use axum::response::{IntoResponse, Response};
use http::StatusCode;

use super::RequestId;
use crate::anthropic::{DecodeError, ErrorResponse, ErrorType, PeekError, encode_error};
use crate::config::BackendKind;
use crate::ir::{Failure, FailureKind};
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
    #[error(
        "{} is not available on backend `{backend}` (kind = \"openai\")",
        short(path)
    )]
    NotOnOpenAi { backend: String, path: String },
    /// A 2xx body the router cannot turn into a Messages response.
    #[error(
        "backend `{backend}` returned a response the router cannot translate: {}",
        cut(detail, 200)
    )]
    BadUpstreamResponse { backend: String, detail: String },
    /// A request Claude Code changes and sends again; the same request would be
    /// refused again (ADR-0025, ADR-0027).
    #[error("{}", cut(reason, 300))]
    Refused {
        backend: String,
        /// What the operator reads in the log and the console, cut.
        reason: String,
        /// The whole message of the response.
        message: String,
        /// `error.details.error_code` of the response.
        code: Option<&'static str>,
    },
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

    /// A backend's `failure` that the client acts on. `images_refused` is what
    /// the client reads when that is a refusal of images, whose words depend on
    /// the client.
    pub fn refused(backend: &str, failure: Failure, images_refused: &str) -> Self {
        let message = match failure.kind {
            FailureKind::ImagesRefused => images_refused.to_owned(),
            _ => encode_error(&failure).error.message,
        };
        RouterError::Refused {
            backend: backend.to_owned(),
            reason: failure.message,
            message,
            code: None,
        }
    }

    pub fn error_type(&self) -> ErrorType {
        match self {
            RouterError::Unauthorized => ErrorType::AuthenticationError,
            RouterError::BadRequest(_)
            | RouterError::BodyRead(_)
            | RouterError::BodyTimeout(_)
            | RouterError::Translate { .. }
            | RouterError::Refused { .. } => ErrorType::InvalidRequestError,
            RouterError::BodyTooLarge { .. } => ErrorType::RequestTooLarge,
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
            | RouterError::Refused { backend, .. } => Some(backend),
            _ => None,
        }
    }

    pub fn into_response(self, request_id: &RequestId) -> Response {
        let status = self.status();
        let (message, code) = match &self {
            RouterError::Refused { message, code, .. } => (message.clone(), *code),
            other => (other.to_string(), None),
        };
        let body = ErrorResponse::new(self.error_type(), message)
            .with_request_id(request_id.as_str())
            .with_error_code(code);
        let mut response = (status, axum::Json(body)).into_response();
        if let Some(backend) = self.backend() {
            response.headers_mut().insert(
                crate::upstream::X_ROUTER_BACKEND.clone(),
                crate::upstream::header_value(backend),
            );
        }
        let sent_again_in_vain = match &self {
            RouterError::Refused { .. } => true,
            // Not for passthrough - the subscription's retries stay Claude
            // Code's own (ADR-0030).
            RouterError::Upstream(UpstreamError::Transport { kind, source, .. }) => {
                *kind != BackendKind::Passthrough && source.is_connect()
            }
            _ => false,
        };
        if sent_again_in_vain {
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
    async fn a_refusal_is_a_400_with_its_whole_message_and_no_retry() {
        let message = format!("prompt is too long: {}", "w".repeat(3000));
        let error = RouterError::Refused {
            backend: "lm".to_owned(),
            reason: format!("line one\n{message}"),
            message: message.clone(),
            code: None,
        };
        let text = error.to_string();
        assert!(!text.contains('\n'), "{text}");
        assert!(text.len() < 1000, "{} chars", text.len());
        let response = error.into_response(&RequestId("rtr_1".to_owned()));
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(response.headers()["x-anthroxy-backend"], "lm");
        assert_eq!(response.headers()["x-should-retry"], "false");
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert_eq!(body["error"]["message"], message);
        assert!(body["error"].get("details").is_none(), "{body}");
        assert_eq!(body["request_id"], "rtr_1");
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
        let error = RouterError::NotOnOpenAi {
            backend: "lm".to_owned(),
            path: format!("/v1/messages/{}", "a".repeat(4096)),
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
