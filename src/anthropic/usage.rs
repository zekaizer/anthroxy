//! Token usage, failures and the first content in a Messages response as the
//! client receives it, event stream or document. Observes bytes; never changes them.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::precedes_content;
use crate::sse::{Frame, Parser};

/// Token counts in the Anthropic sense: `input` excludes what was read from
/// or written to a prompt cache. `None` is a count the backend never gave,
/// which is not a count of zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: Option<u64>,
    /// Known once the response ended: a stream cut before that has the
    /// prompt's counts alone.
    pub output: Option<u64>,
    pub cache_read: u64,
    pub cache_creation: u64,
    /// The backend said something about caching, even if it said zero. A
    /// backend that says nothing is not one that cached nothing, and the
    /// difference decides whether a hit rate can be quoted at all.
    /// Absent from lines written before the field existed, where a non-zero
    /// count is itself the answer; [`TokenUsage::cache_known`] reads both.
    #[serde(default)]
    pub cache_reported: bool,
}

impl TokenUsage {
    /// Whether anything is known about caching for this exchange.
    pub fn cache_known(&self) -> bool {
        self.cache_reported || self.cache_read > 0 || self.cache_creation > 0
    }

    /// Prompt tokens in all: what was sent fresh, read from the cache and
    /// written to it.
    pub fn prompt(&self) -> u64 {
        self.input
            .unwrap_or(0)
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_creation)
    }
}

/// What a scan found once the body ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// `None` when the response carried no usage.
    pub usage: Option<TokenUsage>,
    /// An `error` event or error document: `<type>: <message>`.
    pub error: Option<String>,
    /// Why the model stopped, as the response said it.
    pub stop_reason: Option<String>,
    /// What is missing from an answer that ended without an error: an event
    /// stream that carried nothing or began a message without a `message_stop`
    /// for it, or a message that never got a stop reason.
    pub unfinished: Option<&'static str>,
}

/// A document larger than this is not kept for scanning.
pub const MAX_DOCUMENT_BYTES: usize = 8 * 1024 * 1024;

pub struct UsageScanner {
    body: Body,
    answering: bool,
    usage: Option<TokenUsage>,
    error: Option<String>,
    stop_reason: Option<String>,
    message: Message,
    /// The body is or carries a message, which ends with a stop reason.
    answer: bool,
}

/// How far an event stream got with its message.
#[derive(PartialEq, Eq)]
enum Message {
    /// No event yet.
    Awaited,
    /// Begun, without a `message_stop` for it.
    Open,
    /// Ended, or the stream carries something else than a message.
    Over,
}

enum Body {
    Events(Parser),
    /// `None` once the document outgrew [`MAX_DOCUMENT_BYTES`].
    Document(Option<Vec<u8>>),
    /// The stream stopped being readable; nothing more is scanned.
    Unreadable,
}

impl UsageScanner {
    /// For a body with this `content-type`: an event stream when it says so,
    /// a document otherwise.
    pub fn for_content_type(content_type: Option<&str>) -> Self {
        let events = content_type.is_some_and(|t| {
            t.trim_start()
                .to_ascii_lowercase()
                .starts_with("text/event-stream")
        });
        Self {
            body: if events {
                Body::Events(Parser::new())
            } else {
                Body::Document(Some(Vec::new()))
            },
            answering: false,
            usage: None,
            error: None,
            stop_reason: None,
            answer: false,
            message: if events {
                Message::Awaited
            } else {
                Message::Over
            },
        }
    }

    /// Whether the answer itself has begun: the first content of an event stream,
    /// by [`precedes_content`] as the stream's first-byte clock has it, or the
    /// first chunk of a document.
    pub fn answering(&self) -> bool {
        self.answering
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        match &mut self.body {
            Body::Events(parser) => match parser.feed(chunk) {
                Ok(frames) => self.frames(frames),
                Err(_) => self.body = Body::Unreadable,
            },
            Body::Document(kept) => {
                self.answering = true;
                if let Some(bytes) = kept {
                    if bytes.len() + chunk.len() > MAX_DOCUMENT_BYTES {
                        *kept = None;
                    } else {
                        bytes.extend_from_slice(chunk);
                    }
                }
            }
            Body::Unreadable => {}
        }
    }

    /// The `error` event the stream has carried so far.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn finish(mut self) -> Scan {
        match std::mem::replace(&mut self.body, Body::Unreadable) {
            Body::Events(mut parser) => {
                if let Ok(frames) = parser.finish() {
                    self.frames(frames);
                }
            }
            Body::Document(Some(bytes)) => {
                if let Ok(document) = serde_json::from_slice::<Value>(&bytes) {
                    // vLLM leaves the outer `type` out of a validation error.
                    if document.get("error").is_some_and(|error| !error.is_null()) {
                        self.error = error_text(&document);
                    } else {
                        self.answer =
                            document.get("type").and_then(Value::as_str) == Some("message");
                        self.overlay(document.get("usage"), true);
                        self.stopped(document.get("stop_reason"));
                    }
                }
            }
            Body::Document(None) | Body::Unreadable => {
                self.message = Message::Over;
                self.answer = false;
            }
        }
        let unfinished = if self.message != Message::Over {
            Some("the backend ended the stream early, without `message_stop`")
        } else if self.answer && self.stop_reason.is_none() {
            // vLLM, for a request its engine gave up.
            Some("the backend ended the answer without a `stop_reason`")
        } else {
            None
        };
        Scan {
            usage: self.usage,
            error: self.error,
            stop_reason: self.stop_reason,
            unfinished,
        }
    }

    /// Only frames that can carry usage, a stop reason, an error, the first
    /// content or an end of the message are parsed.
    fn frames(&mut self, frames: Vec<Frame>) {
        for frame in frames {
            if self.message == Message::Awaited {
                self.message = Message::Over;
            }
            if ![
                "\"message_start\"",
                "\"message_stop\"",
                "\"usage\"",
                "\"error\"",
                "\"stop_reason\"",
            ]
            .iter()
            .any(|key| frame.data.contains(key))
                && (self.answering || !frame.data.contains("\"content_block_"))
            {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(&frame.data) else {
                continue;
            };
            match event.get("type").and_then(Value::as_str) {
                Some("message_start") => {
                    self.message = Message::Open;
                    self.answer = true;
                    self.overlay(event.pointer("/message/usage"), false);
                }
                Some("message_stop") => self.message = Message::Over,
                Some("message_delta") => {
                    self.overlay(event.get("usage"), true);
                    self.stopped(event.pointer("/delta/stop_reason"));
                }
                Some("content_block_start" | "content_block_delta") => {
                    self.answering |= !precedes_content(&frame.data);
                }
                Some("error") => self.error = error_text(&event),
                _ => {}
            }
        }
    }

    /// A stop reason that is `null` or not a string says nothing.
    fn stopped(&mut self, reason: Option<&Value>) {
        if let Some(reason) = reason.and_then(Value::as_str) {
            self.stop_reason = Some(reason.to_owned());
        }
    }

    /// Counts are cumulative, so a later value replaces an earlier one; a
    /// field the event leaves out or sends as `null` keeps its value. A
    /// prompt of 0 tokens is a placeholder - no prompt is empty - and reports
    /// nothing, nor does an output of 0 beside it. `generated` is whether the
    /// output count is one: the count a stream opens with is not.
    fn overlay(&mut self, usage: Option<&Value>, generated: bool) {
        let Some(fields) = usage.and_then(Value::as_object) else {
            return;
        };
        let count = |key: &str| fields.get(key).and_then(Value::as_u64);
        let mut counts = [
            count("input_tokens"),
            count("cache_read_input_tokens"),
            // The flat total is the sum of the nested breakdown, so the
            // nested one counts only where there is no flat count.
            count("cache_creation_input_tokens").or_else(|| {
                let nested = fields.get("cache_creation")?.as_object()?;
                Some(
                    nested
                        .values()
                        .filter_map(Value::as_u64)
                        .fold(0, u64::saturating_add),
                )
            }),
        ];
        let mut output = count("output_tokens").filter(|_| generated);
        if counts[0] == Some(0) && counts.iter().flatten().all(|&count| count == 0) {
            counts = [None; 3];
            output = output.filter(|&count| count > 0);
        }
        let [input, cache_read, cache_creation] = counts;
        if output.or(input).or(cache_read).or(cache_creation).is_none() {
            return;
        }
        let totals = self.usage.get_or_insert_default();
        totals.input = input.or(totals.input);
        totals.output = output.or(totals.output);
        totals.cache_read = cache_read.unwrap_or(totals.cache_read);
        totals.cache_creation = cache_creation.unwrap_or(totals.cache_creation);
        // Naming a cache count is the answer, whatever the number in it.
        totals.cache_reported |= cache_read.or(cache_creation).is_some();
    }
}

/// `<type>: <message>` of an Anthropic error event or document.
fn error_text(document: &Value) -> Option<String> {
    let error = document.get("error")?;
    let kind = error.get("type").and_then(Value::as_str);
    let message = error.get("message").and_then(Value::as_str);
    match (kind, message) {
        (Some(kind), Some(message)) => Some(format!("{kind}: {message}")),
        (None, Some(text)) | (Some(text), None) => Some(text.to_owned()),
        (None, None) => Some(match error.as_str() {
            Some(text) => text.to_owned(),
            None => error.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSE: Option<&str> = Some("text/event-stream");
    const JSON: Option<&str> = Some("application/json");

    fn scan(content_type: Option<&str>, chunks: &[&[u8]]) -> Scan {
        let mut scanner = UsageScanner::for_content_type(content_type);
        for chunk in chunks {
            scanner.feed(chunk);
        }
        scanner.finish()
    }

    fn event(name: &str, data: &str) -> String {
        format!("event: {name}\ndata: {data}\n\n")
    }

    /// vLLM closes an answer its engine aborted with a `null` stop reason, on a
    /// stream that ends as it should.
    #[test]
    fn an_answer_without_a_stop_reason_is_unfinished() {
        let stream = |reason: &str| {
            [
                event("message_start", r#"{"type":"message_start","message":{"stop_reason":null,"usage":{"input_tokens":3}}}"#),
                event("message_delta", &format!(r#"{{"type":"message_delta","delta":{{"stop_reason":{reason}}},"usage":{{"output_tokens":9}}}}"#)),
                event("message_stop", r#"{"type":"message_stop"}"#),
            ]
            .concat()
        };
        let document = |reason: &str| {
            format!(
                r#"{{"id":"m","type":"message","content":[],"stop_reason":{reason},"usage":{{"input_tokens":1,"output_tokens":2}}}}"#
            )
        };
        for (reason, unfinished) in [("null", true), (r#""end_turn""#, false)] {
            let scans = [
                scan(SSE, &[stream(reason).as_bytes()]),
                scan(JSON, &[document(reason).as_bytes()]),
            ];
            for scan in scans {
                assert_eq!(scan.unfinished.is_some(), unfinished, "{reason}: {scan:?}");
            }
        }
        let count = scan(JSON, &[br#"{"input_tokens":3}"#]);
        assert_eq!(count.unfinished, None, "a token count is no message");
    }

    #[test]
    fn the_stop_reason_is_read_from_a_stream_and_from_a_document() {
        let stream = [
            event("message_start", r#"{"type":"message_start","message":{"stop_reason":null,"usage":{"input_tokens":3}}}"#),
            event("message_delta", r#"{"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":9}}"#),
        ]
        .concat();
        assert_eq!(
            scan(SSE, &[stream.as_bytes()]).stop_reason.as_deref(),
            Some("tool_use")
        );

        let document = br#"{"id":"m","type":"message","content":[],"stop_reason":"max_tokens","usage":{"input_tokens":1,"output_tokens":2}}"#;
        assert_eq!(
            scan(JSON, &[document]).stop_reason.as_deref(),
            Some("max_tokens")
        );

        let unsaid = event(
            "message_delta",
            r#"{"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":1}}"#,
        );
        assert_eq!(scan(SSE, &[unsaid.as_bytes()]).stop_reason, None);
    }

    #[test]
    fn a_nested_cache_creation_counts_when_there_is_no_flat_total() {
        // The API sends the flat total and the per-lifetime breakdown
        // together, and the flat one is their sum. An Anthropic-compatible
        // backend that sends only the breakdown still wrote those tokens.
        let nested = br#"{"id":"m","type":"message","content":[],"usage":{"input_tokens":1000,"output_tokens":40,"cache_read_input_tokens":24000,"cache_creation":{"ephemeral_5m_input_tokens":400,"ephemeral_1h_input_tokens":100}}}"#;
        assert_eq!(
            scan(None, &[nested]).usage,
            Some(TokenUsage {
                input: Some(1000),
                output: Some(40),
                cache_read: 24000,
                cache_creation: 500,
                cache_reported: true,
            })
        );
        // Both present: the flat total is the sum, so counting both doubles it.
        let both = br#"{"id":"m","type":"message","content":[],"usage":{"input_tokens":1000,"output_tokens":40,"cache_read_input_tokens":24000,"cache_creation_input_tokens":500,"cache_creation":{"ephemeral_5m_input_tokens":400,"ephemeral_1h_input_tokens":100}}}"#;
        assert_eq!(
            scan(None, &[both]).usage,
            Some(TokenUsage {
                input: Some(1000),
                output: Some(40),
                cache_read: 24000,
                cache_creation: 500,
                cache_reported: true,
            })
        );
    }

    #[test]
    fn counts_at_the_edge_saturate_instead_of_wrapping() {
        let body = br#"{"id":"m","type":"message","content":[],"usage":{"input_tokens":18446744073709551615,"output_tokens":1,"cache_read_input_tokens":1,"cache_creation":{"a":18446744073709551615,"b":1}}}"#;
        let usage = scan(None, &[body]).usage.unwrap();
        assert_eq!(usage.cache_creation, u64::MAX);
        assert_eq!(usage.prompt(), u64::MAX);
    }

    #[test]
    fn saying_nothing_about_caching_differs_from_saying_zero() {
        let quiet = br#"{"id":"m","type":"message","content":[],"usage":{"input_tokens":1000,"output_tokens":40}}"#;
        assert_eq!(
            scan(None, &[quiet]).usage,
            Some(TokenUsage {
                input: Some(1000),
                output: Some(40),
                cache_read: 0,
                cache_creation: 0,
                cache_reported: false,
            })
        );
        let told = br#"{"id":"m","type":"message","content":[],"usage":{"input_tokens":1000,"output_tokens":40,"cache_read_input_tokens":0}}"#;
        assert_eq!(
            scan(None, &[told]).usage,
            Some(TokenUsage {
                input: Some(1000),
                output: Some(40),
                cache_read: 0,
                cache_creation: 0,
                cache_reported: true,
            })
        );
    }

    #[test]
    fn a_stream_takes_the_start_usage_and_the_final_output_count() {
        let body = [
            event(
                "message_start",
                r#"{"type":"message_start","message":{"id":"m","usage":{"input_tokens":10,"cache_creation_input_tokens":20,"cache_read_input_tokens":500,"output_tokens":1}}}"#,
            ),
            event(
                "content_block_delta",
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"usage \"error\""}}"#,
            ),
            event(
                "message_delta",
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":42}}"#,
            ),
            event("message_stop", r#"{"type":"message_stop"}"#),
        ]
        .concat();
        let bytes = body.as_bytes();
        // Split inside a frame and inside a UTF-8-free JSON token.
        let scan = scan(SSE, &[&bytes[..37], &bytes[37..211], &bytes[211..]]);
        assert_eq!(
            scan.usage,
            Some(TokenUsage {
                input: Some(10),
                output: Some(42),
                cache_read: 500,
                cache_creation: 20,
                cache_reported: true,
            })
        );
        assert_eq!(scan.error, None);
    }

    #[test]
    fn a_final_delta_with_cumulative_input_overrides_the_start() {
        let body = [
            event(
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":0,"output_tokens":0}}}"#,
            ),
            event(
                "message_delta",
                r#"{"type":"message_delta","usage":{"input_tokens":12,"output_tokens":34,"cache_read_input_tokens":7}}"#,
            ),
        ]
        .concat();
        let scan = scan(SSE, &[body.as_bytes()]);
        assert_eq!(
            scan.usage,
            Some(TokenUsage {
                input: Some(12),
                output: Some(34),
                cache_read: 7,
                cache_creation: 0,
                cache_reported: true,
            })
        );
    }

    fn start(usage: &str) -> String {
        event(
            "message_start",
            &format!(r#"{{"type":"message_start","message":{{"usage":{usage}}}}}"#),
        )
    }

    fn delta(usage: &str) -> String {
        event(
            "message_delta",
            &format!(r#"{{"type":"message_delta","delta":{{}},"usage":{usage}}}"#),
        )
    }

    const ALL_ZERO: &str = r#"{"input_tokens":0,"output_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}"#;

    #[test]
    fn a_prompt_of_no_tokens_is_not_a_report() {
        // LiteLLM opens the stream before its backend answered.
        let known = [
            start(ALL_ZERO),
            delta(r#"{"input_tokens":18000,"output_tokens":100}"#),
        ]
        .concat();
        assert_eq!(
            scan(SSE, &[known.as_bytes()]).usage,
            Some(TokenUsage {
                input: Some(18000),
                output: Some(100),
                ..TokenUsage::default()
            }),
            "nothing was said about caching"
        );
        assert_eq!(scan(SSE, &[start(ALL_ZERO).as_bytes()]).usage, None);

        // What the router writes for a backend that sent no usage at all.
        let zero = r#"{"input_tokens":0,"output_tokens":0}"#;
        let made_up = [start(zero), delta(zero)].concat();
        assert_eq!(scan(SSE, &[made_up.as_bytes()]).usage, None);
        let opening = start(r#"{"input_tokens":0,"output_tokens":1}"#);
        assert_eq!(scan(SSE, &[opening.as_bytes()]).usage, None);
        let document = format!(r#"{{"type":"message","content":[],"usage":{zero}}}"#);
        assert_eq!(scan(JSON, &[document.as_bytes()]).usage, None);

        let kept = [
            start(r#"{"input_tokens":7,"output_tokens":1}"#),
            delta(r#"{"input_tokens":0,"output_tokens":3}"#),
        ]
        .concat();
        assert_eq!(
            scan(SSE, &[kept.as_bytes()]).usage,
            Some(TokenUsage {
                input: Some(7),
                output: Some(3),
                ..TokenUsage::default()
            })
        );
        let output_alone = [
            start(zero),
            delta(r#"{"input_tokens":0,"output_tokens":3}"#),
        ]
        .concat();
        assert_eq!(
            scan(SSE, &[output_alone.as_bytes()]).usage,
            Some(TokenUsage {
                output: Some(3),
                ..TokenUsage::default()
            })
        );
    }

    #[test]
    fn the_output_count_of_a_start_is_a_placeholder() {
        for placeholder in [0, 1] {
            let cut = start(&format!(
                r#"{{"input_tokens":8,"output_tokens":{placeholder},"cache_read_input_tokens":15000}}"#
            ));
            assert_eq!(
                scan(SSE, &[cut.as_bytes()]).usage,
                Some(TokenUsage {
                    input: Some(8),
                    output: None,
                    cache_read: 15000,
                    cache_creation: 0,
                    cache_reported: true,
                })
            );
        }
        let nothing_generated = [
            start(r#"{"input_tokens":8,"output_tokens":1}"#),
            delta(r#"{"output_tokens":0}"#),
        ]
        .concat();
        assert_eq!(
            scan(SSE, &[nothing_generated.as_bytes()]).usage,
            Some(TokenUsage {
                input: Some(8),
                output: Some(0),
                ..TokenUsage::default()
            })
        );
    }

    #[test]
    fn a_null_count_says_nothing() {
        let body = [
            start(r#"{"input_tokens":8,"cache_read_input_tokens":null}"#),
            delta(
                r#"{"input_tokens":null,"output_tokens":321,"cache_creation_input_tokens":null}"#,
            ),
        ]
        .concat();
        assert_eq!(
            scan(SSE, &[body.as_bytes()]).usage,
            Some(TokenUsage {
                input: Some(8),
                output: Some(321),
                ..TokenUsage::default()
            })
        );
    }

    #[test]
    fn a_block_opened_empty_is_no_content_yet() {
        // LiteLLM up to 1.95.1 opens one before its backend has answered.
        let mut scanner = UsageScanner::for_content_type(SSE);
        for (data, answering) in [
            (r#"{"type":"message_start","message":{}}"#, false),
            (
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                false,
            ),
            (
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"a"}}"#,
                true,
            ),
        ] {
            scanner.feed(event("e", data).as_bytes());
            assert_eq!(scanner.answering(), answering, "{data}");
        }
        let mut scanner = UsageScanner::for_content_type(SSE);
        let tool = r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"Read","input":{}}}"#;
        scanner.feed(event("e", tool).as_bytes());
        assert!(scanner.answering());
    }

    #[test]
    fn an_error_event_is_reported() {
        let body = [
            event(
                "message_start",
                r#"{"type":"message_start","message":{"usage":{"input_tokens":3,"output_tokens":0}}}"#,
            ),
            event(
                "error",
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            ),
        ]
        .concat();
        let scan = scan(SSE, &[body.as_bytes()]);
        assert_eq!(scan.error.as_deref(), Some("overloaded_error: Overloaded"));
        assert_eq!(scan.usage.and_then(|u| u.input), Some(3));
    }

    #[test]
    fn a_document_and_an_error_document() {
        let document = br#"{"id":"m","type":"message","content":[{"type":"text","text":"hi"}],"usage":{"input_tokens":5,"output_tokens":7,"cache_read_input_tokens":300}}"#;
        let scan = scan(JSON, &[&document[..20], &document[20..]]);
        assert_eq!(
            scan.usage,
            Some(TokenUsage {
                input: Some(5),
                output: Some(7),
                cache_read: 300,
                cache_creation: 0,
                cache_reported: true,
            })
        );

        let error = br#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#;
        let scan = super::tests::scan(None, &[error]);
        assert_eq!(scan.error.as_deref(), Some("invalid_request_error: bad"));
        assert_eq!(scan.usage, None);
    }

    #[test]
    fn an_error_document_need_not_say_it_is_one() {
        // vLLM's validation errors on `/v1/messages`.
        let vllm = br#"{"error":{"message":"1 validation error:\n  tool type","type":"Bad Request","param":"body.tools.0","code":400}}"#;
        assert_eq!(
            scan(JSON, &[vllm]).error.as_deref(),
            Some("Bad Request: 1 validation error:\n  tool type")
        );
        let bare = br#"{"error":"model not found"}"#;
        assert_eq!(
            scan(JSON, &[bare]).error.as_deref(),
            Some("model not found")
        );
        let message = br#"{"type":"message","content":[],"error":null,"stop_reason":"end_turn"}"#;
        let scan = scan(JSON, &[message]);
        assert_eq!(scan.error, None);
        assert_eq!(scan.stop_reason.as_deref(), Some("end_turn"));
    }

    #[test]
    fn a_body_without_usage_or_that_is_not_json_yields_nothing() {
        assert_eq!(scan(JSON, &[b"not json"]), Scan::default());
        assert_eq!(
            scan(SSE, &[b"data: {\"type\":\"ping\"}\n\n"]),
            Scan::default()
        );
        assert_eq!(scan(SSE, &[b"\xff\xfe\n\n"]), Scan::default());
    }

    #[test]
    fn an_oversized_document_is_not_kept() {
        let mut scanner = UsageScanner::for_content_type(JSON);
        scanner.feed(br#"{"usage":{"input_tokens":1,"output_tokens":1},"pad":""#);
        scanner.feed(&vec![b'x'; MAX_DOCUMENT_BYTES]);
        scanner.feed(br#""}"#);
        assert_eq!(scanner.finish(), Scan::default());
    }
}
