//! The intercepting listener (ADR-0023): `CONNECT` to an Anthropic host is
//! terminated and served request by request, anything else is tunnelled.

pub mod augment;
pub mod ca;
pub mod desktop;
pub mod forward;
pub mod listener;
pub mod monitor;
pub mod plain;
pub mod switch;

/// Claude Code's API host.
pub const API_HOST: &str = "api.anthropic.com";
/// The desktop app's host.
pub const APP_HOST: &str = "claude.ai";
/// The hosts whose `CONNECT` on port 443 is terminated.
pub const HOSTS: [&str; 2] = [API_HOST, APP_HOST];

/// What the listener and the console share for the router's lifetime.
pub struct Runtime {
    /// The address the listener is bound to.
    pub listen: std::net::SocketAddr,
    pub ca_dir: std::path::PathBuf,
    pub authority: ca::Authority,
    pub switch: switch::Switch,
    pub monitor: monitor::Monitor,
}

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

/// `host:port` a tunnel to `host` goes to: its [`origin`]'s.
pub fn tunnel_target(config: Option<&crate::config::InterceptConfig>, host: &str) -> String {
    config
        .and_then(|intercept| intercept.origins.get(host))
        .and_then(|origin| reqwest::Url::parse(origin).ok())
        .and_then(|url| {
            Some(format!(
                "{}:{}",
                url.host_str()?,
                url.port_or_known_default()?
            ))
        })
        .unwrap_or_else(|| format!("{host}:443"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tunnel_goes_to_the_origin_or_the_host_on_443() {
        let config: crate::config::InterceptConfig = toml::from_str(
            "[origins]\n\"claude.ai\" = \"http://127.0.0.1:9000\"\n\"api.anthropic.com\" = \"https://mirror\"\n",
        )
        .unwrap();
        assert_eq!(tunnel_target(Some(&config), APP_HOST), "127.0.0.1:9000");
        assert_eq!(tunnel_target(Some(&config), API_HOST), "mirror:443");
        assert_eq!(tunnel_target(None, API_HOST), "api.anthropic.com:443");
    }
}
