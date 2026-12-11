use http::StatusCode;
use serde::Serialize;
use serde_json::Value;

use crate::ir::{Failure, FailureKind, context_overflow};

/// `error.type` values defined by the Anthropic API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorType {
    InvalidRequestError,
    AuthenticationError,
    PermissionError,
    NotFoundError,
    RequestTooLarge,
    RateLimitError,
    ApiError,
    OverloadedError,
}

impl ErrorType {
    /// The type a backend's status maps to when its body is not an Anthropic
    /// error document (ADR-0010): the six statuses the API defines, `ApiError`
    /// for everything else.
    pub fn from_status(status: StatusCode) -> Self {
        match status {
            StatusCode::BAD_REQUEST => ErrorType::InvalidRequestError,
            StatusCode::UNAUTHORIZED => ErrorType::AuthenticationError,
            StatusCode::FORBIDDEN => ErrorType::PermissionError,
            StatusCode::NOT_FOUND => ErrorType::NotFoundError,
            StatusCode::PAYLOAD_TOO_LARGE => ErrorType::RequestTooLarge,
            StatusCode::TOO_MANY_REQUESTS => ErrorType::RateLimitError,
            _ => ErrorType::ApiError,
        }
    }

    /// The type an `error.type` names, when the API defines it.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "invalid_request_error" => ErrorType::InvalidRequestError,
            "authentication_error" => ErrorType::AuthenticationError,
            "permission_error" => ErrorType::PermissionError,
            "not_found_error" => ErrorType::NotFoundError,
            "request_too_large" => ErrorType::RequestTooLarge,
            "rate_limit_error" => ErrorType::RateLimitError,
            "api_error" => ErrorType::ApiError,
            "overloaded_error" => ErrorType::OverloadedError,
            _ => return None,
        })
    }

    /// The IR kind this type stands for.
    pub fn kind(self) -> FailureKind {
        match self {
            ErrorType::InvalidRequestError => FailureKind::InvalidRequest,
            ErrorType::AuthenticationError => FailureKind::Authentication,
            ErrorType::PermissionError => FailureKind::Permission,
            ErrorType::NotFoundError => FailureKind::NotFound,
            ErrorType::RequestTooLarge => FailureKind::TooLarge,
            ErrorType::RateLimitError => FailureKind::RateLimit,
            ErrorType::ApiError => FailureKind::Upstream,
            ErrorType::OverloadedError => FailureKind::Overloaded,
        }
    }

    /// The type an IR failure is reported as.
    pub fn from_kind(kind: FailureKind) -> Self {
        match kind {
            FailureKind::InvalidRequest | FailureKind::ContextExceeded(_) => {
                ErrorType::InvalidRequestError
            }
            FailureKind::Authentication => ErrorType::AuthenticationError,
            FailureKind::Permission => ErrorType::PermissionError,
            FailureKind::NotFound => ErrorType::NotFoundError,
            FailureKind::TooLarge => ErrorType::RequestTooLarge,
            FailureKind::RateLimit => ErrorType::RateLimitError,
            FailureKind::Overloaded => ErrorType::OverloadedError,
            FailureKind::Upstream => ErrorType::ApiError,
        }
    }

    pub fn status(self) -> StatusCode {
        match self {
            ErrorType::InvalidRequestError => StatusCode::BAD_REQUEST,
            ErrorType::AuthenticationError => StatusCode::UNAUTHORIZED,
            ErrorType::PermissionError => StatusCode::FORBIDDEN,
            ErrorType::NotFoundError => StatusCode::NOT_FOUND,
            ErrorType::RequestTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ErrorType::RateLimitError => StatusCode::TOO_MANY_REQUESTS,
            ErrorType::ApiError => StatusCode::INTERNAL_SERVER_ERROR,
            ErrorType::OverloadedError => StatusCode::from_u16(529).expect("valid"),
        }
    }
}

/// `{"type":"error","error":{"type":..,"message":..},"request_id":..}`
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorResponse {
    #[serde(rename = "type")]
    pub kind: String,
    pub error: ErrorDetail,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorDetail {
    #[serde(rename = "type")]
    pub kind: ErrorType,
    pub message: String,
}

/// How the API starts the message of a request over the context window;
/// Claude Code compacts the conversation on it.
const PROMPT_TOO_LONG: &str = "prompt is too long: ";

fn prompt_too_long(message: &str) -> String {
    format!("{PROMPT_TOO_LONG}{message}")
}

impl ErrorDetail {
    /// The `error` object of a document and of an `error` event alike. A
    /// context overflow is worded as the API words it, `prompt is too long: `
    /// before the origin's message, since that is what a client compacts on.
    pub fn from_failure(failure: &Failure) -> Self {
        let message = match failure.kind {
            FailureKind::ContextExceeded(_) => prompt_too_long(&failure.message),
            _ => failure.message.clone(),
        };
        Self {
            kind: ErrorType::from_kind(failure.kind),
            message,
        }
    }
}

impl ErrorResponse {
    pub fn new(kind: ErrorType, message: impl Into<String>) -> Self {
        Self {
            kind: "error".to_owned(),
            error: ErrorDetail {
                kind,
                message: message.into(),
            },
            request_id: None,
        }
    }

    pub fn with_request_id(mut self, id: impl Into<String>) -> Self {
        self.request_id = Some(id.into());
        self
    }

    pub fn status(&self) -> StatusCode {
        self.error.kind.status()
    }
}

/// An IR failure as the error document the client reads.
pub fn encode_error(failure: &Failure) -> ErrorResponse {
    ErrorResponse {
        kind: "error".to_owned(),
        error: ErrorDetail::from_failure(failure),
        request_id: None,
    }
}

/// An Anthropic error body as an IR failure: a context overflow when its type
/// or message says so, with the sizes its message gives, otherwise the
/// document's own type when it names one the API defines, the status
/// otherwise. `status` is absent when the body did not arrive with one.
pub fn decode_error(status: Option<u16>, raw: &[u8]) -> Failure {
    let document: Option<Value> = serde_json::from_slice(raw).ok();
    let error = document.as_ref().and_then(|d| d.get("error"));
    let name = error.and_then(|e| e.get("type")).and_then(Value::as_str);
    let text = error.and_then(|e| e.get("message")).and_then(Value::as_str);
    let named = name.and_then(ErrorType::from_name).map(ErrorType::kind);
    let kind = match context_overflow(name, text.unwrap_or_default()) {
        Some(overflow) => FailureKind::ContextExceeded(overflow),
        None => named
            .or_else(|| status.map(FailureKind::from_status))
            .unwrap_or(FailureKind::Upstream),
    };
    let message = text.map(str::to_owned).unwrap_or_else(|| {
        String::from_utf8_lossy(raw)
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(MAX_DETAIL)
            .collect()
    });
    Failure::new(kind, message)
}

/// An Anthropic error document from a backend, with a context overflow the
/// backend worded its own way reworded as the API words it. Only
/// `error.message` changes; every other field, and the order of all of them,
/// comes back as the backend sent it. `None` when `raw` is not an error
/// document, or its message is not such an overflow, and is relayed as is.
pub fn reword_error(raw: &[u8]) -> Option<Vec<u8>> {
    let mut document: Value = serde_json::from_slice(raw).ok()?;
    let object = document.as_object_mut()?;
    if object.get("type").and_then(Value::as_str) != Some("error") {
        return None;
    }
    let message = object
        .get_mut("error")?
        .as_object_mut()?
        .get_mut("message")?;
    let text = message.as_str()?;
    if text.starts_with(PROMPT_TOO_LONG) || context_overflow([], text).is_none() {
        return None;
    }
    *message = Value::String(prompt_too_long(text));
    serde_json::to_vec(&document).ok()
}

/// Characters of a body that is not an error document reported as the detail.
const MAX_DETAIL: usize = 160;
