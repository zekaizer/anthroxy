//! Per-attempt clocks on an upstream body: one wall clock for a non-stream
//! response, first-byte then idle for a stream. An event stream is on the
//! first-byte clock until it carries something the model generated, since a
//! backend may open it before it has processed the prompt.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use tokio::time::{Instant, Sleep, sleep_until};

use crate::config::{BackendKind, UpstreamConfig};
use crate::sse::Parser;
use crate::translate;

#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    pub non_stream: Duration,
    pub stream_first_byte: Duration,
    pub stream_idle: Duration,
}

impl Timeouts {
    pub fn from_config(config: &UpstreamConfig) -> Self {
        Self {
            non_stream: config.non_stream_timeout,
            stream_first_byte: config.stream_first_byte_timeout,
            stream_idle: config.stream_idle_timeout,
        }
    }
}

impl Default for Timeouts {
    fn default() -> Self {
        Self::from_config(&UpstreamConfig::default())
    }
}

/// Which configured clock ran out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutClock {
    NonStream,
    StreamFirstByte,
    StreamIdle,
}

impl TimeoutClock {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NonStream => "non_stream_timeout",
            Self::StreamFirstByte => "stream_first_byte_timeout",
            Self::StreamIdle => "stream_idle_timeout",
        }
    }
}

impl std::fmt::Display for TimeoutClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug)]
pub enum BodyError {
    TimedOut(TimeoutClock),
    Upstream(reqwest::Error),
    /// The body outgrew what is read whole; `limit` is the cap in bytes.
    TooLarge {
        limit: usize,
    },
}

impl std::fmt::Display for BodyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut(clock) => {
                write!(f, "upstream.{} elapsed", clock.as_str())
            }
            Self::Upstream(error) => write!(f, "{error}"),
            Self::TooLarge { limit } => write!(f, "body is larger than {limit} bytes"),
        }
    }
}

impl std::error::Error for BodyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TimedOut(_) | Self::TooLarge { .. } => None,
            Self::Upstream(error) => Some(error),
        }
    }
}

/// How the rest of this body is timed, once headers have arrived.
#[derive(Debug, Clone, Copy)]
pub struct BodyClock {
    pub stream: bool,
    /// Whose events the body carries; `None` when it is no event stream, and
    /// then its first chunk is its first content.
    pub events: Option<BackendKind>,
    /// Absolute deadline for a non-stream body, or for a stream's first byte.
    pub deadline: Instant,
    /// Silence allowed after a chunk while no content has arrived, when longer
    /// than `idle`.
    pub first_byte: Duration,
    /// Silence allowed after any other chunk.
    pub idle: Duration,
}

/// An event stream that has carried no content yet.
struct Opening {
    kind: BackendKind,
    parser: Parser,
}

impl Opening {
    /// Whether the stream is still without content after `chunk`. One that
    /// cannot be parsed counts as having some.
    fn continues(&mut self, chunk: &[u8]) -> bool {
        self.parser.feed(chunk).is_ok_and(|frames| {
            frames
                .iter()
                .all(|frame| translate::precedes_content(self.kind, &frame.data))
        })
    }
}

pub struct TimedBody<S> {
    inner: S,
    clock: BodyClock,
    got_first: bool,
    /// `None` once content has arrived, and for a body without events.
    opening: Option<Opening>,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl<S> TimedBody<S> {
    pub fn new(inner: S, clock: BodyClock) -> Self {
        Self {
            inner,
            clock,
            got_first: false,
            opening: clock.events.map(|kind| Opening {
                kind,
                parser: Parser::new(),
            }),
            sleep: None,
        }
    }

    fn waiting(&self) -> TimeoutClock {
        if !self.clock.stream {
            TimeoutClock::NonStream
        } else if !self.got_first || self.opened_only() {
            TimeoutClock::StreamFirstByte
        } else {
            TimeoutClock::StreamIdle
        }
    }

    /// Whether the backend may still be processing the prompt: the stream has
    /// carried no content and stands between events. One that stops inside an
    /// event is broken, and the first-byte clock only ever extends the wait.
    fn opened_only(&self) -> bool {
        self.clock.first_byte > self.clock.idle
            && self
                .opening
                .as_ref()
                .is_some_and(|opening| !opening.parser.mid_frame())
    }

    /// When the clock in force runs out, for a wait that starts now.
    fn until(&self) -> Instant {
        match self.waiting() {
            TimeoutClock::StreamIdle => Instant::now() + self.clock.idle,
            TimeoutClock::StreamFirstByte if self.got_first => {
                Instant::now() + self.clock.first_byte
            }
            TimeoutClock::StreamFirstByte | TimeoutClock::NonStream => self.clock.deadline,
        }
    }
}

impl<S> Stream for TimedBody<S>
where
    S: Stream<Item = Result<Bytes, reqwest::Error>> + Unpin,
{
    type Item = Result<Bytes, BodyError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.inner).poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                self.got_first = true;
                self.opening = self.opening.take_if(|opening| opening.continues(&chunk));
                self.sleep = None;
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(BodyError::Upstream(error)))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                if self.sleep.is_none() {
                    self.sleep = Some(Box::pin(sleep_until(self.until())));
                }
                let clock = self.waiting();
                match self.sleep.as_mut().expect("just set").as_mut().poll(cx) {
                    Poll::Ready(()) => Poll::Ready(Some(Err(BodyError::TimedOut(clock)))),
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use futures_util::StreamExt;

    fn bytes(s: &str) -> Bytes {
        Bytes::from(s.to_owned())
    }

    struct Rx(tokio::sync::mpsc::UnboundedReceiver<Result<Bytes, reqwest::Error>>);

    impl Stream for Rx {
        type Item = Result<Bytes, reqwest::Error>;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            self.0.poll_recv(cx)
        }
    }

    #[tokio::test]
    async fn a_stream_idle_clock_resets_after_a_chunk() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut body = TimedBody::new(
            Rx(rx),
            BodyClock {
                stream: true,
                events: None,
                first_byte: Duration::from_secs(5),
                deadline: Instant::now() + Duration::from_secs(5),
                idle: Duration::from_millis(80),
            },
        );
        tx.send(Ok(bytes("a"))).unwrap();
        assert_eq!(body.next().await.unwrap().unwrap(), bytes("a"));
        tokio::time::sleep(Duration::from_millis(50)).await;
        tx.send(Ok(bytes("b"))).unwrap();
        assert_eq!(body.next().await.unwrap().unwrap(), bytes("b"));
        let started = Instant::now();
        let err = body.next().await.unwrap().unwrap_err();
        assert!(started.elapsed() >= Duration::from_millis(70));
        assert!(matches!(err, BodyError::TimedOut(TimeoutClock::StreamIdle)));
        drop(tx);
    }

    #[tokio::test]
    async fn a_non_stream_clock_does_not_reset() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut body = TimedBody::new(
            Rx(rx),
            BodyClock {
                stream: false,
                events: None,
                first_byte: Duration::from_secs(10),
                deadline: Instant::now() + Duration::from_millis(80),
                idle: Duration::from_secs(10),
            },
        );
        let err = body.next().await.unwrap().unwrap_err();
        assert!(matches!(err, BodyError::TimedOut(TimeoutClock::NonStream)));
        drop(tx);
    }

    const FIRST_BYTE: Duration = Duration::from_secs(300);
    const IDLE: Duration = Duration::from_secs(60);
    const MESSAGE_START: &str = "data: {\"type\":\"message_start\"}\n\n";
    const TEXT_DELTA: &str = "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"a\"}}\n\n";
    const ROLE: &str = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n";

    /// The silence an event stream is allowed after `chunks`, and the clock
    /// that ends it. Needs a paused runtime.
    async fn cut_after(
        kind: BackendKind,
        chunks: &[&str],
        first_byte: Duration,
        idle: Duration,
    ) -> (TimeoutClock, Duration) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut body = TimedBody::new(
            Rx(rx),
            BodyClock {
                stream: true,
                events: Some(kind),
                deadline: Instant::now() + first_byte,
                first_byte,
                idle,
            },
        );
        for chunk in chunks {
            tokio::time::sleep(Duration::from_secs(1)).await;
            tx.send(Ok(bytes(chunk))).unwrap();
            assert_eq!(body.next().await.unwrap().unwrap(), bytes(chunk));
        }
        let started = Instant::now();
        let error = body.next().await.unwrap().unwrap_err();
        let BodyError::TimedOut(clock) = error else {
            panic!("{error}");
        };
        // The timer wheel rounds up to a millisecond.
        (clock, Duration::from_secs(started.elapsed().as_secs()))
    }

    #[tokio::test(start_paused = true)]
    async fn an_event_stream_without_content_is_on_the_first_byte_clock() {
        let (head, tail) = MESSAGE_START.split_at(9);
        for (kind, chunks) in [
            (BackendKind::Anthropic, vec![MESSAGE_START]),
            (BackendKind::Passthrough, vec![MESSAGE_START]),
            (BackendKind::Anthropic, vec![head, tail]),
            (BackendKind::Anthropic, vec![": ping\r\n\r\n"]),
            (BackendKind::OpenAi, vec![": keep-alive\n\n", ROLE]),
        ] {
            assert_eq!(
                cut_after(kind, &chunks, FIRST_BYTE, IDLE).await,
                (TimeoutClock::StreamFirstByte, FIRST_BYTE),
                "{chunks:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_event_stream_with_content_or_unreadable_is_on_the_idle_clock() {
        for (kind, chunks) in [
            (BackendKind::Anthropic, vec![MESSAGE_START, TEXT_DELTA]),
            (
                BackendKind::Anthropic,
                vec![TEXT_DELTA, "event: ping\ndata: {\"type\":\"ping\"}\n\n"],
            ),
            // Stopped inside an event.
            (
                BackendKind::Anthropic,
                vec![MESSAGE_START, &TEXT_DELTA[..40]],
            ),
            // Line ends the parser does not split on.
            (
                BackendKind::Anthropic,
                vec!["data: {\"type\":\"message_start\"}\r\r"],
            ),
            // A document labelled as events.
            (BackendKind::Anthropic, vec!["{\"type\":\"message\"}"]),
            // The other format's events.
            (BackendKind::OpenAi, vec![TEXT_DELTA]),
            (BackendKind::Anthropic, vec![ROLE]),
        ] {
            assert_eq!(
                cut_after(kind, &chunks, FIRST_BYTE, IDLE).await,
                (TimeoutClock::StreamIdle, IDLE),
                "{chunks:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_opened_stream_is_never_allowed_less_than_the_idle_silence() {
        let longer = 2 * FIRST_BYTE;
        assert_eq!(
            cut_after(BackendKind::Anthropic, &[MESSAGE_START], FIRST_BYTE, longer).await,
            (TimeoutClock::StreamIdle, longer)
        );
    }
}
