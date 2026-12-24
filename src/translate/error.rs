use std::borrow::Cow;

use http::StatusCode;

use crate::anthropic;
use crate::config::BackendKind;
use crate::ir::{Failure, FailureKind};

/// An error body from any backend as an IR failure, by the codec its kind
/// calls for. The only place an error decoder is chosen; `status` is absent
/// inside an event stream, where the document's own names are all there is.
pub fn failure(kind: BackendKind, status: Option<u16>, raw: &[u8]) -> Failure {
    match kind {
        BackendKind::OpenAi => crate::openai::decode_error(status, raw),
        BackendKind::Anthropic | BackendKind::Passthrough => anthropic::decode_error(status, raw),
    }
}

/// A backend's error response: what it said, in the IR, and what the router
/// answers in its place.
#[derive(Debug)]
pub struct Refusal {
    /// What the backend said, whatever its kind.
    pub failure: Failure,
    /// `None` when the backend's status, body and headers go out as they came:
    /// a `passthrough` backend's response, and an `anthropic` backend's that
    /// its codec does not read as a failure the client acts on.
    pub reply: Option<Reply>,
}

/// The status and body the client is answered with instead of the backend's.
#[derive(Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: StatusCode,
    pub body: ReplyBody,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReplyBody {
    /// The backend's bytes and `content-type`, as they came.
    AsSent,
    /// The backend's document with its message reworded; its `content-type`
    /// stays.
    Reworded(Vec<u8>),
    /// An Anthropic error document the router wrote, `application/json`.
    Written(Vec<u8>),
    /// Left to the caller: the words of a refusal of images depend on the
    /// client ([`anthropic::images_refused`]).
    ForClient,
}

/// The refusal a backend of `kind` sent as `status` and `raw`. `request_id`
/// goes into a document the router writes from the IR (`openai`); a reworded
/// `anthropic` document keeps the backend's fields.
pub fn refusal(kind: BackendKind, status: StatusCode, raw: &[u8], request_id: &str) -> Refusal {
    let failure = failure(kind, Some(status.as_u16()), raw);
    let reply = match kind {
        BackendKind::Passthrough => None,
        _ if failure.kind == FailureKind::ImagesRefused => Some(Reply {
            status: anthropic::answer_status(&failure, status),
            body: ReplyBody::ForClient,
        }),
        BackendKind::OpenAi => {
            let document = anthropic::encode_error(&failure).with_request_id(request_id);
            Some(Reply {
                status: anthropic::answer_status(&failure, status),
                body: ReplyBody::Written(
                    serde_json::to_vec(&document).expect("an error document serializes"),
                ),
            })
        }
        BackendKind::Anthropic => failure.kind.overflow().map(|overflow| Reply {
            status: anthropic::answer_status(&failure, status),
            body: match anthropic::reword_error(raw, overflow) {
                Some(Cow::Owned(reworded)) => ReplyBody::Reworded(reworded),
                Some(Cow::Borrowed(_)) | None => ReplyBody::AsSent,
            },
        }),
    };
    Refusal { failure, reply }
}
