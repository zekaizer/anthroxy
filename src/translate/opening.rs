use crate::config::BackendKind;
use crate::{anthropic, openai};

/// Whether an event (its `data:` payload) of a stream from a backend of this
/// kind arrived before anything the model generated.
pub fn precedes_content(kind: BackendKind, data: &str) -> bool {
    match kind {
        BackendKind::OpenAi => openai::precedes_content(data),
        BackendKind::Anthropic | BackendKind::Passthrough => anthropic::precedes_content(data),
    }
}
