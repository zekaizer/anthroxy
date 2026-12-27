//! Wire types of the Anthropic Messages API that the router itself produces
//! or inspects, and the codecs between that API and the IR (ADR-0010). For
//! `anthropic` backends everything else is relayed as bytes.

mod decode;
mod drop_tools;
mod error;
mod fragments;
mod images;
mod message;
mod models;
mod opening;
mod params;
mod request;
mod stream;
mod summary;
mod usage;

#[cfg(test)]
mod tests;

pub use decode::{DecodeError, decode};
pub use error::{
    ErrorResponse, ErrorType, SHOULD_RETRY, THREAD_UNSUPPORTED, answer_status, decode_error,
    encode_error, reword_error,
};
pub use images::{carries_image, images_refused};
pub use message::encode as encode_message;
pub use models::{ModelList, ModelObject, decode_models, encode_model, encode_models};
pub use opening::precedes_content;
pub use params::{RequestParams, params};
pub use request::{PeekError, RequestPeek, peek, rewrite};
pub use stream::StreamEncoder;
pub use summary::{RequestSummary, summarize};
pub use usage::{Scan, TokenUsage, UsageScanner};
