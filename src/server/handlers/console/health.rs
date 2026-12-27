//! Whether anything about the running router needs looking at, for the one
//! line of the console that is on screen whichever tab is open.
//!
//! Only two things raise it, and both are things a reader would otherwise
//! have to go and find: a backend whose credential the router does not hold,
//! and a request that failed a moment ago.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::activity::{Activity, ExchangeView, Outcome};
use crate::config::CredentialConfig;
use crate::server::Snapshot;

/// How recently a request has to have failed to still be worth raising.
const RECENT: jiff::SignedDuration = jiff::SignedDuration::from_secs(5 * 60);

/// `attention` is something to look at, `trouble` something that is already
/// stopping requests.
const OK: &str = "ok";
const ATTENTION: &str = "attention";
const TROUBLE: &str = "trouble";

pub fn report(snapshot: &Snapshot, activity: &Activity, now: jiff::Timestamp) -> Value {
    let mut problems: Vec<Value> = Vec::new();
    problems.extend(credentials(snapshot));
    problems.extend(recent_failures(&activity.recent(), now));
    let level = if problems.iter().any(|p| p["level"] == TROUBLE) {
        TROUBLE
    } else if problems.is_empty() {
        OK
    } else {
        ATTENTION
    };
    json!({"level": level, "problems": problems})
}

/// A credential the router cannot produce on demand. Only a command source
/// can fail after startup; a static or environment one is resolved when the
/// configuration is built, and `none` has nothing to hold.
fn credentials(snapshot: &Snapshot) -> Vec<Value> {
    snapshot
        .registry
        .backends()
        .filter(|backend| {
            matches!(
                snapshot
                    .config
                    .backends
                    .get(&backend.name)
                    .map(|config| &config.credential),
                Some(CredentialConfig::Command { .. })
            )
        })
        .filter_map(|backend| {
            let status = backend.credential.status();
            // A value in hand answers the question, whatever earlier runs did.
            if status.masked.is_some() {
                return None;
            }
            match status.refreshes.last() {
                Some(run) if run.error.is_some() => Some(json!({
                    "kind": "credential",
                    "level": TROUBLE,
                    "backend": backend.name,
                    "summary": format!("{}: the credential command failed, so its requests cannot be sent", backend.name),
                    "detail": run.error,
                })),
                // Ran and produced a value that has since expired: the next
                // request runs it again, which is the arrangement working.
                Some(_) => None,
                None => Some(json!({
                    "kind": "credential",
                    "level": ATTENTION,
                    "backend": backend.name,
                    "summary": format!("{}: the credential command has not run yet, so nothing has been proved about it", backend.name),
                    "detail": Value::Null,
                })),
            }
        })
        .collect()
}

fn recent_failures(recent: &[Arc<ExchangeView>], now: jiff::Timestamp) -> Option<Value> {
    let since = now.checked_sub(RECENT).unwrap_or(now);
    let failed: Vec<_> = recent
        .iter()
        .filter(|view| {
            let ran = std::time::Duration::from_millis(view.duration_ms.unwrap_or_default());
            view.received_at + ran >= since && view.outcome == Some(Outcome::Error)
        })
        .collect();
    if failed.is_empty() {
        return None;
    }
    let mut models: Vec<&str> = failed
        .iter()
        .filter_map(|view| view.model.as_deref().or(view.requested_model.as_deref()))
        .collect();
    models.sort_unstable();
    models.dedup();
    Some(json!({
        "kind": "errors",
        "level": ATTENTION,
        "count": failed.len(),
        "summary": format!(
            "{} request(s) failed in the last 5 minutes{}",
            failed.len(),
            if models.is_empty() { String::new() } else { format!(", on {}", models.join(", ")) }
        ),
        "detail": failed.iter().find_map(|view| view.error.clone()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Source;

    #[test]
    fn a_failure_is_recent_by_when_the_request_ended() {
        let activity = Activity::new();
        activity
            .begin(
                "rtr_1",
                Source::Client,
                None,
                "POST",
                "/v1/messages",
                tokio::sync::watch::channel(false).1,
            )
            .fail(502, "died at the end".to_owned());
        let failed = |ran_secs: i64, ended_secs_ago: i64| {
            let now = jiff::Timestamp::now();
            let mut view = activity.recent()[0].as_ref().clone();
            view.duration_ms = Some(ran_secs as u64 * 1000);
            view.received_at = now - jiff::SignedDuration::from_secs(ran_secs + ended_secs_ago);
            recent_failures(&[Arc::new(view)], now)
        };
        assert_eq!(failed(315, 1).expect("it failed a second ago")["count"], 1);
        assert!(failed(315, 301).is_none());
        assert!(failed(0, 301).is_none());
    }
}
