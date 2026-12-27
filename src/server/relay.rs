//! Relays an upstream body to the client chunk by chunk, summarising it in
//! the log and, when a body log is on, recording it.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Instant;

use bytes::Bytes;
use futures_util::Stream;
use tokio::sync::watch;
use tracing::Span;

use crate::activity::BodyFailure;
use crate::observability::Recorder;
use crate::upstream::BodyError;

/// How a relayed body ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayOutcome {
    /// Upstream finished the body.
    Complete,
    /// Upstream failed mid-body, or what it sent was or became a failure.
    UpstreamError(String),
    /// The client went away before the body finished.
    ClientDisconnected,
    /// A stop cut the body before it finished.
    Stopped,
}

impl RelayOutcome {
    /// How a body read to its end went; `failure` is why the client got no
    /// answer out of it.
    pub fn read(failure: Option<String>) -> Self {
        failure.map_or(RelayOutcome::Complete, RelayOutcome::UpstreamError)
    }

    /// How a body dropped unfinished ended, given the stop's cut signal.
    pub fn dropped(cut: &watch::Receiver<bool>) -> Self {
        if *cut.borrow() {
            RelayOutcome::Stopped
        } else {
            RelayOutcome::ClientDisconnected
        }
    }
}

/// Body stream that logs its end exactly once, including when dropped early.
/// The recording is finished on drop - what wraps the stream reads the last of
/// it after the stream ended, and only then knows whether the exchange failed.
pub struct Relay<S> {
    inner: S,
    backend: String,
    span: Span,
    recorder: Option<Recorder>,
    cut: watch::Receiver<bool>,
    started: Instant,
    first_chunk: Option<Instant>,
    bytes: usize,
    chunks: usize,
    /// How the body ended, once it did.
    outcome: Option<RelayOutcome>,
    failure: BodyFailure,
}

impl<S> Relay<S> {
    /// `started` is when the request arrived, for time-to-first-byte; `cut`
    /// tells a stop's cut from a client that left. `failure` is the exchange's
    /// ([`Exchange::failure`](crate::activity::Exchange::failure)): a body the
    /// backend broke off is reported there, and what is there on drop is what
    /// the recording ends with.
    pub fn new(
        inner: S,
        backend: &str,
        span: Span,
        started: Instant,
        recorder: Option<Recorder>,
        cut: watch::Receiver<bool>,
        failure: BodyFailure,
    ) -> Self {
        Self {
            inner,
            backend: backend.to_owned(),
            span,
            recorder,
            cut,
            started,
            first_chunk: None,
            bytes: 0,
            chunks: 0,
            outcome: None,
            failure,
        }
    }

    fn chunk(&mut self, chunk: &Bytes) {
        let _guard = self.span.enter();
        if self.first_chunk.is_none() {
            self.first_chunk = Some(Instant::now());
            tracing::debug!(
                ttfb_ms = self.started.elapsed().as_millis() as u64,
                "first upstream body chunk"
            );
        }
        self.bytes += chunk.len();
        self.chunks += 1;
        tracing::trace!(bytes = chunk.len(), "relayed chunk");
        if let Some(recorder) = &mut self.recorder {
            recorder.chunk(chunk);
        }
    }

    fn end(&mut self, outcome: RelayOutcome) {
        if self.outcome.is_some() {
            return;
        }
        let _guard = self.span.enter();
        let ttfb_ms = self
            .first_chunk
            .map(|t| t.duration_since(self.started).as_millis() as u64);
        let duration_ms = self.started.elapsed().as_millis() as u64;
        match &outcome {
            RelayOutcome::Complete => tracing::info!(
                bytes = self.bytes,
                chunks = self.chunks,
                ttfb_ms,
                duration_ms,
                "response body complete"
            ),
            RelayOutcome::UpstreamError(error) => tracing::warn!(
                bytes = self.bytes,
                chunks = self.chunks,
                duration_ms,
                %error,
                "upstream body failed mid-stream"
            ),
            RelayOutcome::ClientDisconnected => tracing::warn!(
                bytes = self.bytes,
                chunks = self.chunks,
                duration_ms,
                "client disconnected before the response body finished"
            ),
            RelayOutcome::Stopped => tracing::warn!(
                bytes = self.bytes,
                chunks = self.chunks,
                duration_ms,
                "stop cut the response body before it finished"
            ),
        }
        self.outcome = Some(outcome);
    }
}

impl<S> Stream for Relay<S>
where
    S: Stream<Item = Result<Bytes, BodyError>> + Unpin,
{
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(Ok(chunk))) => {
                this.chunk(&chunk);
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(error))) => {
                let text = match &error {
                    BodyError::Upstream(_) => {
                        format!("backend `{}` broke off its response: {error}", this.backend)
                    }
                    BodyError::TimedOut(_) | BodyError::TooLarge { .. } => error.to_string(),
                };
                this.failure.report(text.clone());
                this.end(RelayOutcome::UpstreamError(text));
                Poll::Ready(Some(Err(std::io::Error::other(error))))
            }
            Poll::Ready(None) => {
                this.end(RelayOutcome::Complete);
                Poll::Ready(None)
            }
        }
    }
}

impl<S> Drop for Relay<S> {
    fn drop(&mut self) {
        self.end(RelayOutcome::dropped(&self.cut));
        if let (Some(recorder), Some(ended)) = (self.recorder.take(), self.outcome.take()) {
            let outcome = match (self.failure.get(), ended) {
                (Some(failure), _) => RelayOutcome::UpstreamError(failure),
                // Reported on its way here and cleared: the answer was whole.
                (None, RelayOutcome::UpstreamError(_)) => RelayOutcome::Complete,
                (None, ended) => ended,
            };
            recorder.finish(&outcome);
        }
    }
}
