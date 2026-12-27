use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;

use super::*;
use crate::routing::Match;

fn begin(activity: &Arc<Activity>, id: &str) -> Exchange {
    activity.begin(
        id,
        Source::Client,
        Some("10.0.0.2:5000".into()),
        "POST",
        "/v1/messages",
        tokio::sync::watch::channel(false).1,
    )
}

fn routed(exchange: &Exchange, matched: Match) {
    exchange.requested("claude-haiku-4-5", true, None);
    exchange.routed(
        "claude-haiku-4-5",
        matched,
        "fast",
        "mock",
        BackendKind::Anthropic,
        "mock-fast-v1",
    );
}

#[test]
fn a_long_path_is_kept_cut() {
    let activity = Activity::new();
    let _exchange = activity.begin(
        "rtr_1",
        Source::Client,
        None,
        "POST",
        &format!("/v1/messages/{}", "a".repeat(4096)),
        tokio::sync::watch::channel(false).1,
    );
    assert_eq!(activity.in_flight()[0].path.chars().count(), 201);
}

const SSE: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":9,\"cache_read_input_tokens\":90,\"output_tokens\":1}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\"}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";

#[tokio::test]
async fn a_streamed_exchange_moves_from_in_flight_to_recent_with_its_usage() {
    let activity = Activity::new();
    let exchange = begin(&activity, "rtr_1");
    routed(&exchange, Match::Alias);
    exchange.recording("20260911T000000.000Z-rtr_1".into());
    exchange.responded(200, 2, false, Duration::from_millis(30));

    let in_flight = activity.in_flight();
    assert_eq!(in_flight.len(), 1);
    assert_eq!(in_flight[0].id, "rtr_1");
    assert_eq!(in_flight[0].backend.as_deref(), Some("mock"));
    assert_eq!(in_flight[0].outcome, None);

    let (first, second) = SSE.split_at(40);
    let chunks = vec![
        Ok(Bytes::from(first.to_owned())),
        Ok(Bytes::from(second.to_owned())),
    ];
    let body: Vec<Bytes> = exchange
        .track(
            futures_util::stream::iter(chunks),
            Some("text/event-stream"),
        )
        .map(|chunk| chunk.unwrap())
        .collect()
        .await;
    assert_eq!(
        body.concat(),
        SSE.as_bytes(),
        "bytes pass through untouched"
    );

    assert!(activity.in_flight().is_empty());
    let recent = activity.recent();
    assert_eq!(recent.len(), 1);
    let view = &recent[0];
    assert_eq!(view.outcome, Some(Outcome::Complete));
    assert_eq!(view.status, Some(200));
    assert_eq!(view.attempts, Some(2));
    assert_eq!(view.matched, Some("alias"));
    assert_eq!(view.peer.as_deref(), Some("10.0.0.2:5000"));
    assert_eq!(view.bytes, SSE.len() as u64);
    assert!(view.ttfb_ms.is_some() && view.duration_ms.is_some());
    assert_eq!(
        view.usage,
        Some(TokenUsage {
            input: Some(9),
            output: Some(5),
            cache_read: 90,
            cache_creation: 0,
            cache_reported: true,
        })
    );
    assert_eq!(
        view.recording.as_deref(),
        Some("20260911T000000.000Z-rtr_1")
    );
    assert_eq!(activity.find("rtr_1").map(|v| v.id), Some("rtr_1".into()));
    assert!(
        activity.names().is_empty(),
        "an alias is a configured name, not a tally entry"
    );
}

/// Tracks a 200 body of `content_type` whose parts arrive 40 ms apart.
async fn timed(content_type: &str, parts: &[&str]) -> Arc<ExchangeView> {
    let activity = Activity::new();
    let exchange = begin(&activity, "rtr_t");
    routed(&exchange, Match::Exact);
    exchange.responded(200, 1, false, Duration::ZERO);
    let parts: Vec<Bytes> = parts
        .iter()
        .map(|part| Bytes::from(part.to_string()))
        .collect();
    let body = futures_util::stream::iter(parts).then(|part| async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        Ok(part)
    });
    exchange
        .track(Box::pin(body), Some(content_type))
        .for_each(|_| async {})
        .await;
    activity.recent()[0].clone()
}

#[tokio::test]
async fn an_event_stream_is_timed_to_its_first_content() {
    let start = "data: {\"type\":\"message_start\",\"message\":{}}\n\n";
    let ping = "event: ping\ndata: {\"type\":\"ping\"}\n\n";
    let comment = ": keep-alive\n\n";
    let empty = "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n";
    let quiet = [start, ping, comment, empty];
    let stop = "data: {\"type\":\"message_stop\"}\n\n";
    for content in [
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"name\":\"Read\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"a\"}}\n\n",
    ] {
        let parts = [&quiet[..], &[content, content, stop]].concat();
        let view = timed("text/event-stream", &parts).await;
        let (ttfb, duration) = (view.ttfb_ms.unwrap(), view.duration_ms.unwrap());
        assert!(ttfb >= 200, "the fifth part is the first content: {ttfb}");
        assert!(
            duration >= ttfb + 80,
            "a later content leaves it: {ttfb} {duration}"
        );
    }
    let view = timed("text/event-stream", &quiet).await;
    assert_eq!(view.ttfb_ms, None, "nothing was generated");

    let view = timed("application/json", &["{\"type\":", "\"message\"}"]).await;
    let (ttfb, duration) = (view.ttfb_ms.unwrap(), view.duration_ms.unwrap());
    assert!(
        duration >= ttfb + 40,
        "a document's first byte: {ttfb} {duration}"
    );
}

#[tokio::test]
async fn a_stream_the_client_leaves_or_that_fails_is_recorded_as_such() {
    let activity = Activity::new();
    let exchange = begin(&activity, "rtr_left");
    routed(&exchange, Match::Exact);
    exchange.responded(200, 1, false, Duration::ZERO);
    let mut tracked = exchange.track(
        futures_util::stream::iter(vec![Ok(Bytes::from_static(b"data: {}\n\n"))])
            .chain(futures_util::stream::pending()),
        Some("text/event-stream"),
    );
    assert!(tracked.next().await.is_some());
    drop(tracked);
    assert_eq!(
        activity.recent()[0].outcome,
        Some(Outcome::ClientDisconnected)
    );

    let exchange = begin(&activity, "rtr_broken");
    routed(&exchange, Match::Exact);
    exchange.responded(200, 1, false, Duration::ZERO);
    let chunks: Vec<Result<Bytes, std::io::Error>> =
        vec![Err(std::io::Error::other("connection reset"))];
    let _ = exchange
        .track(
            futures_util::stream::iter(chunks),
            Some("text/event-stream"),
        )
        .collect::<Vec<_>>()
        .await;
    let view = activity.find("rtr_broken").unwrap();
    assert_eq!(view.outcome, Some(Outcome::Error));
    assert_eq!(view.error.as_deref(), Some("connection reset"));
}

#[tokio::test]
async fn a_stream_in_flight_says_when_its_last_bytes_came() {
    let activity = Activity::new();
    let exchange = begin(&activity, "rtr_slow");
    exchange.responded(200, 1, false, Duration::ZERO);
    let mut tracked = exchange.track(
        futures_util::stream::iter(vec![
            Ok(Bytes::from_static(b"data: {}\n\n")),
            Ok(Bytes::from_static(b"data: {}\n\n")),
        ])
        .chain(futures_util::stream::pending()),
        Some("text/event-stream"),
    );
    let last_byte = || activity.in_flight()[0].last_byte_at;
    assert_eq!(last_byte(), None, "nothing came yet");

    let _ = tracked.next().await;
    let first = last_byte();
    assert!(first >= Some(activity.in_flight()[0].received_at));

    tokio::time::sleep(Duration::from_millis(5)).await;
    let _ = tracked.next().await;
    assert!(last_byte() > first, "every chunk moves it");
}

#[tokio::test]
async fn an_error_event_in_a_200_stream_is_an_error() {
    let activity = Activity::new();
    let exchange = begin(&activity, "rtr_overloaded");
    routed(&exchange, Match::Exact);
    exchange.responded(200, 1, false, Duration::ZERO);
    let body = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
    let _ = exchange
        .track(
            futures_util::stream::iter(vec![Ok(Bytes::from(body))]),
            Some("text/event-stream"),
        )
        .collect::<Vec<_>>()
        .await;
    let view = activity.find("rtr_overloaded").unwrap();
    assert_eq!(view.outcome, Some(Outcome::Error));
    assert_eq!(view.error.as_deref(), Some("overloaded_error: Overloaded"));
}

#[test]
fn an_exchange_dropped_before_its_response_is_a_client_that_left() {
    let activity = Activity::new();
    drop(begin(&activity, "rtr_gone"));
    let view = activity.find("rtr_gone").unwrap();
    assert_eq!(view.outcome, Some(Outcome::ClientDisconnected));
    assert!(activity.in_flight().is_empty());
}

#[test]
fn an_exchange_the_client_is_to_send_another_way_is_no_error() {
    let activity = Activity::new();
    let exchange = begin(&activity, "rtr_thread");
    routed(&exchange, Match::Exact);
    exchange.ask_to_resend(400, "`fast` keeps no thread state".into());
    let view = activity.find("rtr_thread").unwrap();
    assert_eq!(
        (view.status, view.outcome, view.error.as_deref()),
        (
            Some(400),
            Some(Outcome::AskedToResend),
            Some("`fast` keeps no thread state")
        )
    );
    assert!(view.duration_ms.is_some());
    assert!(activity.in_flight().is_empty());
}

#[test]
fn router_failures_upstream_errors_and_buffered_bodies() {
    let activity = Activity::new();
    let hint = Hint {
        summary: "do this".into(),
        snippet: None,
    };
    let exchange = begin(&activity, "rtr_404");
    exchange.requested("ghost", false, None);
    exchange.unrouted("ghost", hint.clone());
    exchange.fail(404, "model `ghost` is not served".into());
    let view = activity.find("rtr_404").unwrap();
    assert_eq!(
        (view.status, view.outcome, view.error.as_deref()),
        (
            Some(404),
            Some(Outcome::Error),
            Some("model `ghost` is not served")
        )
    );
    assert_eq!(view.hints, std::slice::from_ref(&hint));
    assert!(view.duration_ms.is_some());

    let exchange = begin(&activity, "rtr_400");
    routed(&exchange, Match::Default);
    exchange.responded(400, 1, false, Duration::ZERO);
    let body = format!(
        "{{\"type\":\"error\",\"error\":{{\"type\":\"invalid_request_error\",\"message\":\"bad\"}},\"pad\":\"{}\"}}",
        "x".repeat(ERROR_BODY_BYTES)
    );
    exchange.upstream_error(body.as_bytes(), vec![hint.clone()]);
    exchange.finish_body(400, body.as_bytes(), Some("application/json"));
    let view = activity.find("rtr_400").unwrap();
    assert_eq!(view.outcome, Some(Outcome::Error));
    assert_eq!(view.error.as_deref(), Some("invalid_request_error: bad"));
    assert!(view.error_body.as_ref().unwrap().len() <= ERROR_BODY_BYTES);
    assert_eq!(view.hints, [hint]);
    assert_eq!(view.bytes, body.len() as u64);

    let exchange = begin(&activity, "rtr_doc");
    routed(&exchange, Match::Exact);
    exchange.responded(200, 1, false, Duration::ZERO);
    exchange.finish_body(
        200,
        br#"{"type":"message","stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":2}}"#,
        Some("application/json"),
    );
    let view = activity.find("rtr_doc").unwrap();
    assert_eq!(view.outcome, Some(Outcome::Complete));
    assert_eq!(view.usage.and_then(|u| u.output), Some(2));
    assert!(view.ttfb_ms.is_some());

    let recent: Vec<String> = activity.recent().iter().map(|v| v.id.clone()).collect();
    assert_eq!(recent, ["rtr_doc", "rtr_400", "rtr_404"], "newest first");
}

#[test]
fn recent_is_bounded() {
    let activity = Activity::new();
    for i in 0..RECENT + 5 {
        begin(&activity, &format!("rtr_{i}")).fail(500, "x".into());
    }
    let recent = activity.recent();
    assert_eq!(recent.len(), RECENT);
    assert_eq!(recent[0].id, format!("rtr_{}", RECENT + 4));
    assert!(activity.find("rtr_0").is_none());
}

#[test]
fn unknown_and_defaulted_names_are_tallied_within_bounds() {
    let activity = Activity::new();
    for _ in 0..3 {
        let exchange = begin(&activity, "rtr_u");
        exchange.unrouted(
            "ghost",
            Hint {
                summary: "alias it".into(),
                snippet: None,
            },
        );
        exchange.fail(404, "x".into());
    }
    let exchange = begin(&activity, "rtr_d");
    routed(&exchange, Match::Default);
    exchange.fail(502, "x".into());

    let names = activity.names();
    assert_eq!(names.len(), 2);
    assert_eq!(names[0].name, "claude-haiku-4-5", "most recent first");
    assert_eq!((names[0].unknown, names[0].defaulted), (0, 1));
    assert_eq!((names[1].name.as_str(), names[1].unknown), ("ghost", 3));

    let mut tally = names::NameTally::default();
    tally.unknown(&"n\n".repeat(500));
    assert!(!tally.list()[0].name.contains('\n'));
    assert!(tally.list()[0].name.chars().count() < 300);
    for i in 0..names::NAMES + 10 {
        tally.unknown(&format!("name-{i}"));
    }
    let list = tally.list();
    assert_eq!(list.len(), names::NAMES);
    assert_eq!(list[0].name, format!("name-{}", names::NAMES + 9));
}
