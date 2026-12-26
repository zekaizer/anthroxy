use std::borrow::Cow;

use http::{HeaderName, StatusCode};
use serde::Serialize;
use serde_json::Value;

use crate::ir::{Failure, FailureKind, Overflow, context_overflow, refuses_images};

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
            FailureKind::InvalidRequest
            | FailureKind::ContextExceeded(_)
            | FailureKind::ImagesRefused => ErrorType::InvalidRequestError,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<ErrorCode>,
}

/// `error.details`: the code a client acts on instead of the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorCode {
    pub error_code: &'static str,
}

/// The code with which the API refuses a thread for a model that keeps none.
/// Claude Code then sends the turn again without `thread`, and sends that model
/// none for the rest of the session (ADR-0027).
pub const THREAD_UNSUPPORTED: &str = "thread_unsupported_request";

/// How the API starts the message of a prompt over the context window;
/// Claude Code compacts the conversation on it, and reads `N tokens > M` right
/// after it.
const PROMPT_TOO_LONG: &str = "prompt is too long: ";

/// How the API starts the message of a prompt that fits with an output that
/// does not; Claude Code lowers `max_tokens` on it instead of compacting.
const MAX_TOKENS_OVERFLOW: &str = "input length and `max_tokens` exceed context limit: ";

/// The message of a context overflow, chosen from its sizes alone. `words` is
/// the origin's own message; it follows the numbers in parentheses, since
/// Claude Code reads them only when no digit stands between the phrase and the
/// first number.
fn overflow_message(overflow: Overflow, words: &str) -> String {
    match overflow {
        Overflow::Prompt { tokens, limit } => {
            format!("{PROMPT_TOO_LONG}{tokens} tokens > {limit} maximum ({words})")
        }
        Overflow::Output {
            prompt,
            requested,
            limit,
        } => format!("{MAX_TOKENS_OVERFLOW}{prompt} + {requested} > {limit} ({words})"),
        Overflow::Unmeasured { .. } => format!("{PROMPT_TOO_LONG}{words}"),
    }
}

impl ErrorDetail {
    /// The `error` object of a document and of an `error` event alike. A
    /// context overflow is worded by [`overflow_message`]; every other kind
    /// keeps the origin's message.
    pub fn from_failure(failure: &Failure) -> Self {
        let message = match failure.kind {
            FailureKind::ContextExceeded(overflow) => overflow_message(overflow, &failure.message),
            _ => failure.message.clone(),
        };
        Self {
            kind: ErrorType::from_kind(failure.kind),
            message,
            details: None,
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
                details: None,
            },
            request_id: None,
        }
    }

    pub fn with_request_id(mut self, id: impl Into<String>) -> Self {
        self.request_id = Some(id.into());
        self
    }

    pub fn with_error_code(mut self, error_code: Option<&'static str>) -> Self {
        self.error.details = error_code.map(|error_code| ErrorCode { error_code });
        self
    }

    pub fn status(&self) -> StatusCode {
        self.error.kind.status()
    }
}

/// The header that tells Claude Code whether to send a refused request again.
/// It sends a 400 again when the header says `true`, and acts on a 5xx at once
/// when it says `false`; a failure the client acts on
/// ([`FailureKind::client_acts`]) is answered with `false`, and so is a request
/// whose backend cannot be connected to (ADR-0030).
pub static SHOULD_RETRY: HeaderName = HeaderName::from_static("x-should-retry");

/// The status the client is answered with for `failure`, refused with
/// `upstream`: kept, except for a failure the client acts on, which takes the
/// status of its error type (400) whatever the origin used. Claude Code acts on
/// that 400 at once, where a 5xx first goes through its retries.
pub fn answer_status(failure: &Failure, upstream: StatusCode) -> StatusCode {
    if failure.kind.client_acts() {
        ErrorType::from_kind(failure.kind).status()
    } else {
        upstream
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
/// or message says so, with the sizes its message gives, a refusal of images
/// when its message says so, otherwise the document's own type when it names
/// one the API defines, the status otherwise. `status` is absent when the body
/// did not arrive with one.
pub fn decode_error(status: Option<u16>, raw: &[u8]) -> Failure {
    let document: Option<Value> = serde_json::from_slice(raw).ok();
    let error = document.as_ref().and_then(|d| d.get("error"));
    let name = error.and_then(|e| e.get("type")).and_then(Value::as_str);
    let text = error.and_then(|e| e.get("message")).and_then(Value::as_str);
    let named = name.and_then(ErrorType::from_name).map(ErrorType::kind);
    let kind = match context_overflow(name, text.unwrap_or_default()) {
        Some(overflow) => FailureKind::ContextExceeded(overflow),
        None if text.is_some_and(refuses_images) => FailureKind::ImagesRefused,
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

/// `raw`, an Anthropic error document a backend sent, with its message worded
/// for `overflow` by [`overflow_message`]. Only `error.message` changes; every
/// other field, and the order of all of them, comes back as the backend sent
/// it. A message that already starts with either wording comes back as `raw`,
/// so a second router in a chain relays what the first wrote. `None` when
/// `raw` is not an error document with a string message.
pub fn reword_error(raw: &[u8], overflow: Overflow) -> Option<Cow<'_, [u8]>> {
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
    if text.starts_with(PROMPT_TOO_LONG) || text.starts_with(MAX_TOKENS_OVERFLOW) {
        return Some(Cow::Borrowed(raw));
    }
    *message = Value::String(overflow_message(overflow, text));
    serde_json::to_vec(&document).ok().map(Cow::Owned)
}

/// Characters of a body that is not an error document reported as the detail.
const MAX_DETAIL: usize = 160;
