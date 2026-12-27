//! Tracking one request from arrival to the end of its response body.

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::Stream;
use tokio::sync::watch;

use super::{Activity, ERROR_BODY_BYTES, ExchangeView, Hint, Outcome};
use crate::anthropic::{RequestParams, RequestSummary, UsageScanner};
use crate::config::BackendKind;
use crate::routing::Match;
use crate::text::cut;

/// `anthropic-beta` flags kept; a client sends a handful.
const MAX_BETAS: usize = 32;

/// Runs once with the finished view.
type OnFinish = Box<dyn FnOnce(&ExchangeView) + Send>;

/// Updates one [`ExchangeView`]. Finishing moves it from in flight to recent;
/// dropping it unfinished records a client that went away, or a failure once
/// a stop cut what was in flight.
pub struct Exchange {
    activity: Arc<Activity>,
    view: Arc<Mutex<ExchangeView>>,
    started: Instant,
    finished: bool,
    on_finish: Option<OnFinish>,
    cut: watch::Receiver<bool>,
    failure: BodyFailure,
}

/// Why a streamed body failed, shared by what relays the backend's bytes and
/// [`Tracked`], which reads what the client gets. The exchange and the recording
/// both end with it, so that they agree.
#[derive(Clone, Default)]
pub struct BodyFailure(Arc<Mutex<Option<String>>>);

impl BodyFailure {
    /// Reports a failure, and returns the one that was reported first.
    pub fn report(&self, failure: String) -> String {
        self.lock().get_or_insert(failure).clone()
    }

    pub fn get(&self) -> Option<String> {
        self.lock().clone()
    }

    /// The client got a whole answer, whatever became of the connection to the
    /// backend after it.
    fn clear(&self) {
        *self.lock() = None;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Exchange {
    pub(super) fn new(
        activity: Arc<Activity>,
        view: ExchangeView,
        cut: watch::Receiver<bool>,
    ) -> Self {
        let view = Arc::new(Mutex::new(view));
        activity.register(&view);
        Self {
            activity,
            view,
            started: Instant::now(),
            finished: false,
            on_finish: None,
            cut,
            failure: BodyFailure::default(),
        }
    }

    /// The stop's cut signal this exchange was started with, for what else
    /// the request drops unfinished.
    pub fn cut_signal(&self) -> watch::Receiver<bool> {
        self.cut.clone()
    }

    pub fn failure(&self) -> BodyFailure {
        self.failure.clone()
    }

    /// Runs once with the finished view, after it joined the recent list.
    pub fn on_finish(&mut self, then: impl FnOnce(&ExchangeView) + Send + 'static) {
        self.on_finish = Some(Box::new(then));
    }

    fn update(&self, change: impl FnOnce(&mut ExchangeView)) {
        change(&mut self.view.lock().unwrap_or_else(|p| p.into_inner()));
    }

    fn elapsed_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// The request's body arrived whole, whatever it holds.
    pub fn arrived(&self, bytes: usize) {
        self.update(|v| v.params.bytes = bytes as u64);
    }

    pub fn requested(&self, model: &str, stream: bool, effort: Option<&str>) {
        self.update(|v| {
            v.requested_model = Some(cut(model, 200));
            v.stream = stream;
            v.effort = effort.map(|effort| cut(effort, 40));
        });
    }

    /// Where the request sits in its turn, read from the client's body.
    pub fn turn(&self, summary: &RequestSummary) {
        self.update(|v| {
            v.prompt = summary.prompt.clone();
            v.step = summary.step.clone();
            v.answers = summary.answers;
        });
    }

    /// What the request asked for besides its content.
    pub fn asked(&self, mut params: RequestParams) {
        params.thinking = params.thinking.map(|thinking| cut(&thinking, 40));
        self.update(|v| v.params = params);
    }

    /// Who sent the request, from its headers: the `user-agent` and the
    /// `anthropic-beta` flags of every such header.
    pub fn client(&self, headers: &http::HeaderMap) {
        let agent = headers
            .get(http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(|agent| cut(agent, 200));
        let mut betas: Vec<String> = Vec::new();
        let flags = headers
            .get_all("anthropic-beta")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .filter(|flag| !flag.is_empty())
            .map(|flag| cut(flag, 100));
        for flag in flags {
            if betas.len() < MAX_BETAS && !betas.contains(&flag) {
                betas.push(flag);
            }
        }
        self.update(|v| {
            v.client = agent;
            v.betas = betas;
        });
    }

    /// Claude Code's session id, as the client sent it.
    pub fn session(&self, id: &str) {
        self.update(|v| v.session = Some(cut(id, 200)));
    }

    /// The request named a model no route serves; tallied. `hint` is the way
    /// to have it served.
    pub fn unrouted(&self, model: &str, hint: Hint) {
        self.activity.names_mut().unknown(model);
        self.update(|v| v.hints.push(hint));
    }

    /// `requested` is what the client named; a [`Match::Default`] is tallied.
    pub fn routed(
        &self,
        requested: &str,
        matched: Match,
        model: &str,
        backend: &str,
        kind: BackendKind,
        upstream_model: &str,
    ) {
        if matched == Match::Default {
            self.activity.names_mut().defaulted(requested);
        }
        self.update(|v| {
            v.matched = Some(match matched {
                Match::Exact => "exact",
                Match::Alias => "alias",
                Match::Default => "default",
            });
            v.model = Some(model.to_owned());
            v.backend = Some(backend.to_owned());
            v.kind = Some(kind);
            v.upstream_model = Some(upstream_model.to_owned());
        });
    }

    pub fn recording(&self, entry: String) {
        self.update(|v| v.recording = Some(entry));
    }

    /// The backend was given up on after `attempts`.
    pub fn unreachable(&self, attempts: u32) {
        self.update(|v| v.attempts = Some(attempts));
    }

    /// Response headers arrived from the backend.
    pub fn responded(
        &self,
        status: u16,
        attempts: u32,
        credential_refreshed: bool,
        latency: Duration,
    ) {
        self.update(|v| {
            v.status = Some(status);
            v.attempts = Some(attempts);
            v.credential_refreshed = credential_refreshed;
            v.latency_ms = Some(latency.as_millis() as u64);
        });
    }

    /// The backend answered an error; its body is kept, cut.
    pub fn upstream_error(&self, body: &[u8], hints: Vec<Hint>) {
        let kept = &body[..body.len().min(ERROR_BODY_BYTES)];
        let mut text = String::from_utf8_lossy(kept).into_owned();
        while text.len() > ERROR_BODY_BYTES {
            text.pop();
        }
        self.update(|v| {
            v.error_body = Some(text);
            v.hints = hints;
        });
    }

    /// The router's own answer to the client is `bytes` long.
    pub fn answer_size(&self, bytes: u64) {
        self.update(|v| v.bytes = bytes);
    }

    /// The router answered `status` itself.
    pub fn fail(self, status: u16, error: String) {
        self.answered(status, error, Outcome::Error);
    }

    /// The router answered `status` itself and `reason` is why the client has
    /// to send the turn in another form.
    pub fn ask_to_resend(self, status: u16, reason: String) {
        self.answered(status, reason, Outcome::AskedToResend);
    }

    fn answered(mut self, status: u16, error: String, outcome: Outcome) {
        self.update(|v| {
            v.status = Some(status);
            v.error = Some(error);
        });
        self.finish(outcome);
    }

    /// The whole body went to the client at once. Returns why the exchange
    /// failed, if it did.
    pub fn finish_body(
        mut self,
        status: u16,
        body: &[u8],
        content_type: Option<&str>,
    ) -> Option<String> {
        let mut scanner = UsageScanner::for_content_type(content_type);
        scanner.feed(body);
        let answering = scanner.answering();
        let scan = scanner.finish();
        let failure = scan
            .error
            .or_else(|| (status >= 400).then(|| cut(&String::from_utf8_lossy(body), 200)));
        let ttfb = self.elapsed_ms();
        self.update(|v| {
            v.status = Some(status);
            v.ttfb_ms = answering.then_some(ttfb);
            v.last_byte_at = Some(jiff::Timestamp::now());
            v.bytes = body.len() as u64;
            v.usage = scan.usage;
            v.stop_reason = scan.stop_reason.as_deref().map(|reason| cut(reason, 40));
            v.error = failure.clone();
        });
        self.finish(if failure.is_some() {
            Outcome::Error
        } else {
            Outcome::Complete
        });
        failure
    }

    /// Wraps the body stream the client reads.
    pub fn track<S>(self, inner: S, content_type: Option<&str>) -> Tracked<S> {
        Tracked {
            inner,
            scanner: Some(UsageScanner::for_content_type(content_type)),
            exchange: Some(self),
        }
    }

    fn finish(&mut self, outcome: Outcome) {
        if self.finished {
            return;
        }
        self.finished = true;
        let duration = self.elapsed_ms();
        self.update(|v| {
            v.outcome = Some(outcome);
            v.duration_ms = Some(duration);
        });
        let done = self.activity.complete(&self.view);
        if let Some(then) = self.on_finish.take() {
            then(&done);
        }
    }
}

impl Drop for Exchange {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if *self.cut.borrow() {
            // A request cut before its response started was answered 503.
            self.update(|v| {
                v.status.get_or_insert(503);
                v.error = Some(STOPPED.to_owned());
            });
            self.finish(Outcome::Error);
        } else {
            self.finish(Outcome::ClientDisconnected);
        }
    }
}

const STOPPED: &str = "a stop cut the request before it finished";

/// Body stream that reports to its [`Exchange`] as the client reads it.
pub struct Tracked<S> {
    inner: S,
    scanner: Option<UsageScanner>,
    /// Taken when the body ends.
    exchange: Option<Exchange>,
}

impl<S> Tracked<S> {
    fn chunk(&mut self, chunk: &Bytes) {
        let Some(scanner) = &mut self.scanner else {
            return;
        };
        scanner.feed(chunk);
        if let Some(exchange) = &self.exchange {
            if let Some(error) = scanner.error() {
                exchange.failure.report(error.to_owned());
            }
            let elapsed = exchange.elapsed_ms();
            exchange.update(|v| {
                if scanner.answering() {
                    v.ttfb_ms.get_or_insert(elapsed);
                }
                v.last_byte_at = Some(jiff::Timestamp::now());
                v.bytes += chunk.len() as u64;
            });
        }
    }

    /// Ends the exchange; `outcome` is `None` for a body dropped in flight,
    /// which is a client that went away unless the body had told it of a
    /// failure: a client hangs up on an `error` event.
    fn end(&mut self, outcome: Option<Result<(), String>>) {
        let Some(mut exchange) = self.exchange.take() else {
            return;
        };
        let scan = self
            .scanner
            .take()
            .map(UsageScanner::finish)
            .unwrap_or_default();
        let failure = match &outcome {
            Some(Err(error)) => Some(error.clone()),
            Some(Ok(())) if scan.error.is_none() && scan.unfinished => {
                Some("the backend ended the stream early, without `message_stop`".to_owned())
            }
            _ => scan.error,
        }
        .map(|failure| exchange.failure.report(failure));
        if outcome.is_some() && failure.is_none() {
            exchange.failure.clear();
        }
        exchange.update(|v| {
            v.usage = scan.usage.or(v.usage);
            v.stop_reason = scan.stop_reason.as_deref().map(|reason| cut(reason, 40));
            if failure.is_some() {
                v.error = failure.clone();
            }
        });
        match (outcome, failure) {
            (_, Some(_)) => exchange.finish(Outcome::Error),
            (Some(_), None) => exchange.finish(Outcome::Complete),
            (None, None) => drop(exchange),
        }
    }
}

impl<S> Stream for Tracked<S>
where
    S: Stream<Item = Result<Bytes, std::io::Error>> + Unpin,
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
                this.end(Some(Err(error.to_string())));
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                this.end(Some(Ok(())));
                Poll::Ready(None)
            }
        }
    }
}

impl<S> Drop for Tracked<S> {
    fn drop(&mut self) {
        self.end(None);
    }
}
