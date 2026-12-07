//! The intercepting listener (ADR-0023): `CONNECT` to an Anthropic host is
//! terminated and served request by request, anything else is tunnelled.

pub mod augment;
pub mod ca;
pub mod forward;
pub mod listener;
pub mod plain;
pub mod switch;

/// Claude Code's API host.
pub const API_HOST: &str = "api.anthropic.com";
/// The desktop app's host.
pub const APP_HOST: &str = "claude.ai";
/// The hosts whose `CONNECT` on port 443 is terminated.
pub const HOSTS: [&str; 2] = [API_HOST, APP_HOST];

/// Request extension: the intercepted host a request arrived for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Intercepted(pub &'static str);

/// The origin requests for `host` go to: `intercept.origins`, else the host
/// itself over HTTPS.
pub fn origin(config: Option<&crate::config::InterceptConfig>, host: &str) -> String {
    config
        .and_then(|intercept| intercept.origins.get(host).cloned())
        .unwrap_or_else(|| format!("https://{host}"))
}
