use std::time::Duration;

use super::*;
use crate::activity::{Outcome, Source};
use crate::anthropic::TokenUsage;

fn ts(text: &str) -> jiff::Timestamp {
    text.parse().unwrap()
}

fn record(at: &str, model: Option<&str>) -> StatsRecord {
    StatsRecord {
        v: SCHEMA,
        ts: ts(at),
        id: format!("rtr_{at}"),
        source: Source::Client,
        requested_model: model.map(str::to_owned),
        model: model.map(str::to_owned),
        matched: model.map(|_| "exact".to_owned()),
        backend: model.map(|_| "mock".to_owned()),
        upstream_model: model.map(str::to_owned),
        stream: true,
        effort: Some("high".to_owned()),
        status: Some(200),
        attempts: Some(1),
        credential_refreshed: false,
        latency_ms: Some(50),
        ttfb_ms: Some(100),
        duration_ms: Some(1100),
        bytes: 10,
        outcome: Outcome::Complete,
        usage: Some(TokenUsage {
            input: Some(10),
            output: Some(50),
            cache_read: 80,
            cache_creation: 10,
            cache_reported: true,
        }),
    }
}

#[test]
fn a_line_round_trips_and_tolerates_fields_it_does_not_know() {
    let original = record("2026-09-11T10:00:00Z", Some("fast"));
    let line = serde_json::to_string(&original).unwrap();
    assert!(line.starts_with("{\"v\":2,"), "{line}");
    assert_eq!(
        serde_json::from_str::<StatsRecord>(&line).unwrap(),
        original
    );

    let newer = line.replacen("{\"v\":2,", "{\"v\":2,\"added_later\":[1],", 1);
    assert_eq!(
        serde_json::from_str::<StatsRecord>(&newer).unwrap(),
        original
    );
}

#[test]
fn records_land_in_the_file_of_their_utc_date_and_read_back_by_range() {
    let dir = tempfile::tempdir().unwrap();
    let log = StatsLog::open(&dir.path().join("stats"), Duration::from_secs(86400)).unwrap();
    for at in [
        "2026-09-09T23:59:59Z",
        "2026-09-10T00:00:01Z",
        "2026-09-10T12:00:00Z",
    ] {
        log.append_blocking(&record(at, Some("fast"))).unwrap();
    }
    let mut files: Vec<String> = std::fs::read_dir(log.dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(
        files,
        ["requests-2026-09-09.jsonl", "requests-2026-09-10.jsonl"]
    );

    std::fs::write(
        log.dir().join("requests-2026-09-10.jsonl"),
        format!(
            "{}not json\n",
            std::fs::read_to_string(log.dir().join("requests-2026-09-10.jsonl")).unwrap()
        ),
    )
    .unwrap();
    assert_eq!(log.read(None).len(), 3, "a malformed line is skipped");
    let since: Vec<jiff::Timestamp> = log
        .read(Some(ts("2026-09-10T06:00:00Z")))
        .iter()
        .map(|r| r.ts)
        .collect();
    assert_eq!(since, [ts("2026-09-10T12:00:00Z")]);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(log.dir()), 0o700);
        assert_eq!(mode(&log.dir().join("requests-2026-09-09.jsonl")), 0o600);
    }
}

#[test]
fn prune_removes_whole_days_past_retention_only() {
    let dir = tempfile::tempdir().unwrap();
    let log = StatsLog::open(dir.path(), Duration::from_secs(2 * 86400)).unwrap();
    for name in [
        "requests-2026-09-07.jsonl",
        "requests-2026-09-08.jsonl",
        "requests-2026-09-09.jsonl",
        "requests-2026-09-11.jsonl",
        "notes.txt",
        "requests-garbage.jsonl",
    ] {
        std::fs::write(dir.path().join(name), "").unwrap();
    }
    // Cutoff 2026-09-09T12:00Z: the 8th ended before it, the 9th did not.
    assert_eq!(log.prune(ts("2026-09-11T12:00:00Z")), 2);
    let mut left: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "notes.txt",
            "requests-2026-09-09.jsonl",
            "requests-2026-09-11.jsonl",
            "requests-garbage.jsonl"
        ]
    );
    let keep = StatsLog::open(dir.path(), Duration::ZERO).unwrap();
    assert_eq!(keep.prune(ts("2030-01-01T00:00:00Z")), 0);
}

#[tokio::test]
async fn append_off_the_request_path_reaches_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let log = StatsLog::open(dir.path(), Duration::ZERO).unwrap();
    log.append(record("2026-09-11T10:00:00Z", Some("fast")));
    for _ in 0..100 {
        if log.read(None).len() == 1 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the appended record never reached the file");
}

#[test]
fn ranges_parse_and_start_where_they_say() {
    let now = ts("2026-09-11T12:00:00Z");
    assert_eq!(Range::parse("1d"), Some(Range::Day));
    assert_eq!(Range::parse("7d"), Some(Range::Week));
    assert_eq!(Range::parse("30d"), Some(Range::Month));
    assert_eq!(Range::parse("all"), Some(Range::All));
    assert_eq!(Range::parse("2d"), None);
    assert_eq!(Range::Day.since(now), Some(ts("2026-09-10T12:00:00Z")));
    assert_eq!(Range::Month.since(now), Some(ts("2026-08-12T12:00:00Z")));
    assert_eq!(Range::All.since(now), None);
}

#[test]
fn aggregation_by_model_and_day() {
    let mut records = Vec::new();
    // fast: 20 successful streams on the 10th with ttfb 1..=20 ms.
    for i in 1..=20u64 {
        let mut r = record("2026-09-10T10:00:00Z", Some("fast"));
        r.ttfb_ms = Some(i);
        r.duration_ms = Some(i + 1000);
        records.push(r);
    }
    // fast: a retried 502 and a disconnect on the 11th.
    let mut failed = record("2026-09-11T09:00:00Z", Some("fast"));
    failed.status = Some(502);
    failed.outcome = Outcome::Error;
    failed.attempts = Some(3);
    failed.usage = None;
    failed.ttfb_ms = Some(1);
    records.push(failed);
    let mut left = record("2026-09-11T09:30:00Z", Some("fast"));
    left.outcome = Outcome::ClientDisconnected;
    left.usage = Some(TokenUsage {
        input: Some(5),
        ..TokenUsage::default()
    });
    records.push(left);
    // smart: one error event inside a 200 stream.
    let mut overloaded = record("2026-09-11T10:00:00Z", Some("smart"));
    overloaded.outcome = Outcome::Error;
    records.push(overloaded);
    // An unrouted 404.
    let mut unknown = record("2026-09-11T11:00:00Z", None);
    unknown.status = Some(404);
    unknown.outcome = Outcome::Error;
    unknown.usage = None;
    records.push(unknown);

    let report = aggregate(&records, Range::All, ts("2026-09-11T12:00:00Z"));
    assert_eq!(report.range, "all");
    assert_eq!(report.total.requests, 24);
    assert_eq!(report.total.errors, 3);
    assert_eq!(report.total.disconnects, 1);

    let keys: Vec<&str> = report.models.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(
        keys,
        ["fast", "(unrouted)", "smart"],
        "most requests first, then by key"
    );
    let fast = &report.models[0];
    assert_eq!(fast.key, "fast");
    assert_eq!(fast.backend.as_deref(), Some("mock"));
    assert_eq!(
        (fast.requests, fast.errors, fast.retried, fast.disconnects),
        (22, 1, 1, 1)
    );
    assert_eq!((fast.ttfb_p50_ms, fast.ttfb_p95_ms), (Some(10), Some(19)));
    assert_eq!(
        (fast.duration_p50_ms, fast.duration_p95_ms),
        (Some(1010), Some(1019))
    );
    assert_eq!(fast.input_tokens, 20 * 10 + 5);
    assert_eq!(fast.output_tokens, 20 * 50);
    assert_eq!(fast.cache_read_tokens, 20 * 80);
    assert_eq!(fast.cache_creation_tokens, 20 * 10);
    // The disconnected request ended before its counts were whole, so its five
    // prompt tokens are in no hit rate: 1,600 read of the 2,000 that the
    // twenty requests which did report caching sent.
    assert_eq!(fast.cache_silent, 1);
    let hit = fast.cache_hit_rate.unwrap();
    assert!(
        (hit - 1600.0 / (200.0 + 1600.0 + 200.0)).abs() < 1e-9,
        "{hit}"
    );
    // 1000 output tokens over sum(duration - ttfb) = 20 * 1000 ms.
    let rate = fast.output_tokens_per_second.unwrap();
    assert!((rate - 50.0).abs() < 1e-9, "{rate}");

    let smart = report.models.iter().find(|r| r.key == "smart").unwrap();
    assert_eq!((smart.requests, smart.errors), (1, 1));
    assert_eq!(
        smart.ttfb_p50_ms, None,
        "a failed exchange has no latency sample"
    );
    let unrouted = report
        .models
        .iter()
        .find(|r| r.key == "(unrouted)")
        .unwrap();
    assert_eq!(
        (unrouted.requests, unrouted.errors, unrouted.backend.clone()),
        (1, 1, None)
    );
    assert_eq!(unrouted.cache_hit_rate, None);
    assert_eq!(unrouted.output_tokens_per_second, None);

    let days: Vec<(&str, u64)> = report
        .days
        .iter()
        .map(|r| (r.key.as_str(), r.requests))
        .collect();
    assert_eq!(days, [("2026-09-10", 20), ("2026-09-11", 4)]);
}

#[test]
fn token_totals_saturate_instead_of_wrapping() {
    let mut a = record("2026-09-21T10:00:00Z", Some("m"));
    a.usage = Some(TokenUsage {
        input: Some(u64::MAX),
        output: Some(u64::MAX),
        cache_read: u64::MAX,
        cache_creation: u64::MAX,
        cache_reported: true,
    });
    let b = a.clone();
    let report = aggregate(&[a, b], Range::All, ts("2026-09-21T12:00:00Z"));
    assert_eq!(report.total.input_tokens, u64::MAX);
    assert_eq!(report.total.cache_read_tokens, u64::MAX);
    assert_eq!(report.models[0].output_tokens, u64::MAX);
}

#[test]
fn generation_needs_a_complete_stream_with_time_after_the_first_content() {
    let sample = generation(true, true, Some(100), Some(2100), Some(50));
    assert_eq!(
        sample,
        Some(Generation {
            tokens: 50,
            millis: 2000
        })
    );
    assert!((sample.unwrap().tokens_per_second() - 25.0).abs() < 1e-9);
    for (stream, complete, ttfb, duration, output) in [
        (false, true, Some(100), Some(2100), Some(50)),
        (true, false, Some(100), Some(2100), Some(50)),
        (true, true, None, Some(2100), Some(50)),
        (true, true, Some(100), None, Some(50)),
        (true, true, Some(100), Some(100), Some(50)),
        // An answer handed over in one go.
        (true, true, Some(100), Some(199), Some(50)),
        (true, true, Some(100), Some(2100), Some(0)),
        (true, true, Some(100), Some(2100), None),
    ] {
        assert_eq!(
            generation(stream, complete, ttfb, duration, output),
            None,
            "{stream} {complete} {ttfb:?} {duration:?} {output:?}"
        );
    }
}

fn at(when: &str) -> StatsRecord {
    record(when, Some("fast"))
}

fn keys_and_requests(report: &Report) -> Vec<(String, u64)> {
    report
        .series
        .iter()
        .map(|row| (row.key.clone(), row.requests))
        .collect()
}

#[test]
fn a_day_is_a_series_of_hours_with_the_quiet_ones_filled() {
    let records = [
        at("2026-09-11T10:05:00Z"),
        at("2026-09-11T10:59:59Z"),
        at("2026-09-11T10:30:00Z"),
        at("2026-09-11T12:10:00Z"),
    ];
    let report = aggregate(&records, Range::Day, ts("2026-09-11T12:30:00Z"));
    assert_eq!(report.bucket, "1h");
    let series = keys_and_requests(&report);
    assert_eq!(series.len(), 25, "12:00 yesterday through 12:00 today");
    assert_eq!(series[0], ("2026-09-10T12:00:00Z".to_owned(), 0));
    assert_eq!(series[22], ("2026-09-11T10:00:00Z".to_owned(), 3));
    assert_eq!(series[23], ("2026-09-11T11:00:00Z".to_owned(), 0));
    assert_eq!(series[24], ("2026-09-11T12:00:00Z".to_owned(), 1));
    let busy = &report.series[22];
    assert_eq!(busy.output_tokens, 150);
    assert_eq!(busy.ttfb_p50_ms, Some(100));
    assert!(busy.output_tokens_per_second.is_some());
    assert_eq!(report.series[23].ttfb_p50_ms, None);
}

#[test]
fn a_week_is_drawn_in_six_hours_and_everything_in_days() {
    let week = aggregate(
        &[at("2026-09-08T07:00:00Z")],
        Range::Week,
        ts("2026-09-11T12:30:00Z"),
    );
    assert_eq!(week.bucket, "6h");
    let series = keys_and_requests(&week);
    assert_eq!(series.len(), 29);
    assert_eq!(series[0].0, "2026-09-04T12:00:00Z");
    assert_eq!(series[28].0, "2026-09-11T12:00:00Z");
    assert!(series.contains(&("2026-09-08T06:00:00Z".to_owned(), 1)));

    let everything = aggregate(
        &[at("2026-09-09T05:00:00Z"), at("2026-09-11T01:00:00Z")],
        Range::All,
        ts("2026-09-11T12:30:00Z"),
    );
    assert_eq!(everything.bucket, "1d");
    assert_eq!(
        keys_and_requests(&everything),
        [
            ("2026-09-09T00:00:00Z".to_owned(), 1),
            ("2026-09-10T00:00:00Z".to_owned(), 0),
            ("2026-09-11T00:00:00Z".to_owned(), 1)
        ]
    );
    assert!(
        aggregate(&[], Range::All, ts("2026-09-11T12:30:00Z"))
            .series
            .is_empty()
    );
}

#[test]
fn fallbacks_are_the_names_the_default_model_or_nothing_served() {
    let mut records = Vec::new();
    for at in ["2026-09-11T08:00:00Z", "2026-09-11T09:00:00Z"] {
        let mut r = record(at, Some("fast"));
        r.requested_model = Some("claude-haiku-4-5-20251001".into());
        r.matched = Some("default".into());
        records.push(r);
    }
    let mut alias = record("2026-09-11T09:30:00Z", Some("fast"));
    alias.requested_model = Some("claude-haiku-4-5".into());
    alias.matched = Some("alias".into());
    records.push(alias);
    let mut unknown = record("2026-09-11T10:00:00Z", None);
    unknown.requested_model = Some("ghost".into());
    unknown.status = Some(404);
    unknown.outcome = Outcome::Error;
    unknown.usage = None;
    records.push(unknown);
    // A body without a model never named one.
    let mut unparsed = record("2026-09-11T10:30:00Z", None);
    unparsed.status = Some(400);
    unparsed.outcome = Outcome::Error;
    records.push(unparsed);

    let report = aggregate(&records, Range::All, ts("2026-09-11T12:00:00Z"));
    assert_eq!(report.total.defaulted, 2);
    let fast = report.models.iter().find(|row| row.key == "fast").unwrap();
    assert_eq!(fast.defaulted, 2);
    assert_eq!(
        report.fallbacks,
        [
            Fallback {
                requested: "claude-haiku-4-5-20251001".into(),
                model: Some("fast".into()),
                requests: 2,
                last_seen: ts("2026-09-11T09:00:00Z"),
            },
            Fallback {
                requested: "ghost".into(),
                model: None,
                requests: 1,
                last_seen: ts("2026-09-11T10:00:00Z"),
            },
        ]
    );
}

/// A record of a request whose turn the client sends again in another form.
fn asked_to_resend(at: &str, model: &str) -> StatsRecord {
    let mut asked = record(at, Some(model));
    asked.status = Some(400);
    asked.outcome = Outcome::AskedToResend;
    asked.attempts = None;
    asked.usage = None;
    asked
}

#[test]
fn a_request_the_client_was_told_to_send_another_way_is_in_no_figure() {
    let mut asked = asked_to_resend("2026-09-10T08:00:00Z", "fast");
    asked.requested_model = Some("claude-haiku-4-5".into());
    asked.matched = Some("default".into());
    let mut resent = record("2026-09-11T08:00:00Z", Some("fast"));
    resent.requested_model = Some("claude-haiku-4-5".into());
    resent.matched = Some("default".into());
    let mut refused = record("2026-09-11T09:00:00Z", Some("fast"));
    refused.status = Some(400);
    refused.outcome = Outcome::Error;
    let now = ts("2026-09-11T12:00:00Z");
    let counted = [resent, refused];
    let mut records = vec![asked, asked_to_resend("2026-09-11T08:30:00Z", "smart")];
    records.extend(counted.clone());

    for range in [Range::Day, Range::All] {
        let report = aggregate(&records, range, now);
        assert_eq!((report.total.requests, report.total.errors), (2, 1));
        assert_eq!(report, aggregate(&counted, range, now));
    }
}

#[test]
fn a_range_holding_only_requests_told_to_go_another_way_is_an_empty_one() {
    let asked = [asked_to_resend("2026-09-11T08:00:00Z", "fast")];
    let now = ts("2026-09-11T12:00:00Z");
    assert_eq!(
        aggregate(&asked, Range::All, now),
        aggregate(&[], Range::All, now)
    );
}

#[test]
fn a_line_written_before_matched_existed_reads_as_unknown() {
    let mut line = serde_json::to_value(record("2026-09-11T08:00:00Z", Some("fast"))).unwrap();
    line.as_object_mut().unwrap().remove("matched");
    let read: StatsRecord = serde_json::from_value(line).unwrap();
    assert_eq!(read.matched, None);
}

#[test]
fn a_credential_re_send_is_counted_apart_from_retries() {
    let mut refreshed = record("2026-09-11T08:00:00Z", Some("fast"));
    refreshed.attempts = Some(2);
    refreshed.credential_refreshed = true;
    let mut refreshed_then_retried = record("2026-09-11T08:10:00Z", Some("fast"));
    refreshed_then_retried.attempts = Some(3);
    refreshed_then_retried.credential_refreshed = true;
    let mut retried = record("2026-09-11T08:20:00Z", Some("fast"));
    retried.attempts = Some(2);

    let report = aggregate(
        &[refreshed, refreshed_then_retried, retried],
        Range::All,
        ts("2026-09-11T12:00:00Z"),
    );
    assert_eq!(report.total.credential_refreshed, 2);
    assert_eq!(
        report.total.retried, 2,
        "a re-send after a rejected credential is not a retry"
    );
}

#[test]
fn a_hit_rate_counts_only_the_requests_that_reported_caching() {
    // vLLM ships with prefix caching on and its reporting flag off, so a
    // range can hold requests that cached well and said nothing about it.
    // Averaging their prompt into the denominator reads as a cache that is
    // failing, which is the opposite of what happened.
    let mut silent = record("2026-09-11T10:00:00Z", Some("fast"));
    silent.usage = Some(TokenUsage {
        input: Some(900),
        output: Some(50),
        cache_read: 0,
        cache_creation: 0,
        cache_reported: false,
    });
    let mut telling = record("2026-09-11T10:01:00Z", Some("other"));
    telling.usage = Some(TokenUsage {
        input: Some(20),
        output: Some(50),
        cache_read: 80,
        cache_creation: 0,
        cache_reported: true,
    });
    let report = aggregate(
        &[silent.clone(), telling.clone()],
        Range::Day,
        "2026-09-11T12:00:00Z".parse().unwrap(),
    );
    assert_eq!(
        report.total.cache_hit_rate,
        Some(0.8),
        "80 of the 100 that were told"
    );
    assert_eq!(report.total.cache_silent, 1);

    // LiteLLM leaves a count of zero out, so a backend that reports a hit of a
    // model and says nothing of the next request tells of a miss. What it
    // served before says nothing yet: its reporting may have been turned on.
    telling.model = silent.model.clone();
    telling.upstream_model = silent.upstream_model.clone();
    let before = silent.clone();
    silent.ts = ts("2026-09-11T10:02:00Z");
    let report = aggregate(
        &[before, telling, silent.clone()],
        Range::Day,
        "2026-09-11T12:00:00Z".parse().unwrap(),
    );
    for row in [&report.total, &report.models[0], &report.days[0]] {
        assert_eq!(row.cache_hit_rate, Some(0.08), "80 of 1,000: {}", row.key);
        assert_eq!(row.cache_silent, 1, "{}", row.key);
    }

    // Nothing reported at all: there is no rate to quote, not a rate of zero.
    let report = aggregate(
        &[silent],
        Range::Day,
        "2026-09-11T12:00:00Z".parse().unwrap(),
    );
    assert_eq!(report.models[0].cache_hit_rate, None);
    assert_eq!(report.models[0].cache_silent, 1);
}

/// A day of misses alone reads as a backend without cache counters, unless what
/// it reported the day before is known.
#[test]
fn a_report_before_the_range_tells_a_miss_in_it() {
    let mut hit = record("2026-09-09T10:00:00Z", Some("fast"));
    hit.usage.as_mut().unwrap().cache_reported = true;
    let mut miss = record("2026-09-11T10:00:00Z", Some("fast"));
    miss.usage = Some(TokenUsage {
        input: Some(100),
        output: Some(50),
        cache_read: 0,
        cache_creation: 0,
        cache_reported: false,
    });
    let report = aggregate(&[hit, miss], Range::Day, ts("2026-09-11T12:00:00Z"));
    assert_eq!(report.total.requests, 1, "what came before is in no figure");
    assert_eq!(report.days.len(), 1);
    assert_eq!(report.total.cache_hit_rate, Some(0.0));
    assert_eq!(report.total.cache_silent, 0);
}

/// Comparing models over time needs each model's own points on the buckets
/// the whole report already uses, zeros included: two series read against one
/// another only when they share an axis.
#[test]
fn every_model_gets_a_series_on_the_report_s_own_buckets() {
    let now = ts("2026-09-20T12:00:00Z");
    let records = vec![
        record("2026-09-20T09:30:00Z", Some("fast")),
        record("2026-09-20T09:40:00Z", Some("fast")),
        record("2026-09-20T11:10:00Z", Some("smart")),
    ];
    let report = aggregate(&records, Range::Day, now);

    let buckets: Vec<&str> = report.series.iter().map(|row| row.key.as_str()).collect();
    for model in ["fast", "smart"] {
        let series = report
            .model_series
            .get(model)
            .unwrap_or_else(|| panic!("no series for {model}"));
        let keys: Vec<&str> = series.iter().map(|row| row.key.as_str()).collect();
        assert_eq!(keys, buckets, "{model} rides the report's own buckets");
    }
    let fast = &report.model_series["fast"];
    let smart = &report.model_series["smart"];
    assert_eq!(fast.iter().map(|r| r.requests).sum::<u64>(), 2);
    assert_eq!(smart.iter().map(|r| r.requests).sum::<u64>(), 1);
    // The hour that held both models' absence is a zero, not a gap.
    let busy = fast.iter().position(|r| r.requests > 0).expect("fast ran");
    assert_eq!(
        smart[busy].requests, 0,
        "a quiet bucket is present with zero"
    );
    // Every bucket of every series is accounted for in the total.
    for (i, row) in report.series.iter().enumerate() {
        let per_model: u64 = report.model_series.values().map(|s| s[i].requests).sum();
        assert_eq!(per_model, row.requests, "bucket {i} adds up");
    }
}
