//! A failure on its way between wire formats. Names no wire format.

use super::Overflow;

/// What a backend refused, or what went wrong reading its answer. `message`
/// is the origin's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
}

/// The kinds a client can act on differently. A codec maps its own names
/// onto these; nothing here spells a wire format's vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    InvalidRequest,
    /// The request does not fit the model's context window, with the sizes
    /// the origin gave.
    ContextExceeded(Overflow),
    /// The model takes no images and the request holds some.
    ImagesRefused,
    Authentication,
    Permission,
    NotFound,
    TooLarge,
    RateLimit,
    Overloaded,
    /// The origin failed on its own side, or named nothing the router knows.
    Upstream,
}

impl FailureKind {
    /// The kind an HTTP status stands for; anything else is `Upstream`.
    pub fn from_status(status: u16) -> Self {
        match status {
            400 => FailureKind::InvalidRequest,
            401 => FailureKind::Authentication,
            403 => FailureKind::Permission,
            404 => FailureKind::NotFound,
            413 => FailureKind::TooLarge,
            429 => FailureKind::RateLimit,
            529 => FailureKind::Overloaded,
            _ => FailureKind::Upstream,
        }
    }

    /// Whether the status alone said nothing beyond "it failed", so what the
    /// body names is worth taking instead.
    pub fn is_unspecific(self) -> bool {
        self == FailureKind::Upstream
    }

    /// Whether Claude Code changes the request itself once it is told in words
    /// it knows, so that sending the same request again is no use.
    pub fn client_acts(self) -> bool {
        matches!(
            self,
            FailureKind::ContextExceeded(_) | FailureKind::ImagesRefused
        )
    }

    /// The sizes of a context overflow; `None` for every other kind.
    pub fn overflow(self) -> Option<Overflow> {
        match self {
            FailureKind::ContextExceeded(overflow) => Some(overflow),
            _ => None,
        }
    }
}

/// Longest message kept; a backend's error text is cut here, so no
/// exchange record or error document carries more.
pub const MAX_MESSAGE_CHARS: usize = 4096;

impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        let mut message = message.into();
        if let Some((at, _)) = message.char_indices().nth(MAX_MESSAGE_CHARS) {
            message.truncate(at);
            message.push('…');
        }
        Self { kind, message }
    }

    /// A failure the router itself found in what a backend sent.
    pub fn upstream(message: impl Into<String>) -> Self {
        Self::new(FailureKind::Upstream, message)
    }
}
