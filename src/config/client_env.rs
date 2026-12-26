//! The environment variables that point Claude Code at the router and the
//! settings it reads per model, rendered for a POSIX shell, PowerShell or
//! `settings.json`.

use std::net::{Ipv6Addr, SocketAddr};

use super::{Config, EnvSecretError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum EnvFormat {
    /// `export NAME=value` lines for bash/zsh
    Sh,
    /// `$env:NAME = "value"` lines for PowerShell on the Windows host
    Powershell,
    /// An `"env"` object, and `"modelSettings"` when a model declares a
    /// window, to paste into ~/.claude/settings.json
    Json,
}

/// The host clients use: `explicit` when given, else the address
/// `server.listen` binds, `localhost` when it binds every interface.
pub fn host(config: &Config, explicit: Option<&str>) -> String {
    listen_host(config.server.listen, explicit)
}

/// [`host`] for any listener's address.
fn listen_host(listen: SocketAddr, explicit: Option<&str>) -> String {
    if let Some(host) = explicit {
        return bracket_ipv6(host);
    }
    match listen.ip() {
        ip if ip.is_unspecified() => "localhost".to_owned(),
        ip => bracket_ipv6(&ip.to_string()),
    }
}

/// `http://<host>:<listen port>`.
pub fn base_url(config: &Config, host: &str) -> String {
    format!("http://{host}:{}", config.server.listen.port())
}

/// `http://<host>:<port>` of the intercepting listener at `listen`, with
/// `explicit` as in [`host`].
pub(crate) fn proxy_url(listen: SocketAddr, explicit: Option<&str>) -> String {
    format!("http://{}:{}", listen_host(listen, explicit), listen.port())
}

/// The `anthroxy claude` command line for the router reading `config_path`:
/// `--config` only when that is not the default file, quoted for a POSIX
/// shell.
pub fn launcher(config_path: Option<&std::path::Path>, intercept: bool) -> String {
    let config = config_path
        .filter(|path| *path != super::default_path())
        .map(|path| format!(" --config {}", sh_quote(&path.display().to_string())))
        .unwrap_or_default();
    let mode = if intercept { " --intercept" } else { "" };
    format!("anthroxy{config} claude{mode}")
}

/// Every variable [`ClientEnv::gateway`] can set: what a session meant for
/// the intercepting listener must not inherit.
pub const GATEWAY_NAMES: [&str; 6] = [
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY",
    "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT",
    "CLAUDE_CODE_MAX_CONTEXT_TOKENS",
    "ANTHROPIC_MODEL",
];

/// The largest `context_window` a model declares: the window Claude Code
/// assumes for an id it does not recognise. `None` when no model declares one.
pub fn largest_window(config: &Config) -> Option<u64> {
    config.models.iter().filter_map(|m| m.context_window).max()
}

/// The smallest `autoCompactWindow` Claude Code takes for a model; it ignores
/// a smaller one, so none is written.
pub const AUTO_COMPACT_FLOOR: u64 = 100_000;

/// `autoCompactWindow` by model id, then by its aliases, in configuration
/// order, for each declared window of at least [`AUTO_COMPACT_FLOOR`].
pub(crate) fn compact_windows(config: &Config) -> Vec<(String, u64)> {
    config
        .models
        .iter()
        .filter_map(|m| Some((m, m.context_window?)))
        .filter(|(_, window)| *window >= AUTO_COMPACT_FLOOR)
        .flat_map(|(m, window)| {
            std::iter::once(&m.id)
                .chain(&m.aliases)
                .map(move |name| (name.clone(), window))
        })
        .collect()
}

/// What Claude Code is told to reach the router, derived from the
/// configuration when it is built and not changed afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientEnv {
    entry: Entry,
    /// In output order.
    vars: Vec<(&'static str, String)>,
    /// [`compact_windows`].
    windows: Vec<(String, u64)>,
}

/// The way in Claude Code is pointed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Entry {
    /// `ANTHROPIC_BASE_URL` at the router.
    Gateway,
    /// The intercepting listener as Claude Code's HTTPS proxy.
    Intercept,
}

impl ClientEnv {
    /// The variables for the router at `base_url`. Fails only when `/v1`
    /// needs a token that is in a variable it cannot read.
    pub fn gateway(config: &Config, base_url: &str) -> Result<Self, EnvSecretError> {
        let default_model = config
            .routing
            .default_model
            .clone()
            .or_else(|| config.models.first().map(|m| m.id.clone()))
            .unwrap_or_default();
        let windows = compact_windows(config);
        let mut vars = vec![("ANTHROPIC_BASE_URL", base_url.to_owned())];
        if config.server.v1_auth != super::V1Auth::None {
            vars.push(("ANTHROPIC_AUTH_TOKEN", config.server.token.resolve()?));
        }
        vars.push(("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY", "1".to_owned()));
        // Without it Claude Code compacts at the assumed window less about
        // 33000 tokens; set while no window reaches the floor, because with a
        // window of 64000 that compaction thrashed (Claude Code 2.1.341).
        if windows.is_empty() {
            vars.push((
                "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT",
                "1".to_owned(),
            ));
        }
        if let Some(window) = largest_window(config) {
            vars.push(("CLAUDE_CODE_MAX_CONTEXT_TOKENS", window.to_string()));
        }
        vars.push(("ANTHROPIC_MODEL", default_model));
        Ok(Self {
            entry: Entry::Gateway,
            vars,
            windows,
        })
    }

    /// `HTTPS_PROXY` at the intercepting listener and `NODE_EXTRA_CA_CERTS` at
    /// its CA, with the declared windows; `None` without `[intercept]`. No
    /// variable that reaches every model is set, so Anthropic's own models
    /// keep what Claude Code knows of them.
    pub fn intercept(config: &Config) -> Option<Self> {
        let intercept = config.intercept.as_ref()?;
        let vars = vec![
            ("HTTPS_PROXY", proxy_url(intercept.listen, None)),
            (
                "NODE_EXTRA_CA_CERTS",
                intercept
                    .ca_dir
                    .join(crate::intercept::ca::CERT_FILE)
                    .display()
                    .to_string(),
            ),
        ];
        Some(Self {
            entry: Entry::Intercept,
            vars,
            windows: compact_windows(config),
        })
    }

    /// The variables, in output order. For the intercepting listener the
    /// first is the proxy.
    pub fn vars(&self) -> &[(&'static str, String)] {
        &self.vars
    }

    /// `wsl_localhost` adds the note that the Windows host needs the
    /// distribution's address to the gateway's shell output; no other entry or
    /// format carries it.
    pub fn render(&self, format: EnvFormat, wsl_localhost: bool) -> String {
        let mut out = String::new();
        match format {
            EnvFormat::Sh => {
                out.push_str(match self.entry {
                    Entry::Gateway => {
                        "# Point Claude Code at anthroxy (paste into your shell or profile)\n"
                    }
                    Entry::Intercept => {
                        "# Send Claude Code through anthroxy's intercepting listener\n"
                    }
                });
                for (name, value) in &self.vars {
                    out.push_str(&format!("export {name}={}\n", sh_quote(value)));
                }
                match self.entry {
                    Entry::Gateway => {
                        out.push_str(
                            "# ANTHROPIC_MODEL is the model Claude Code starts with; /model switches later.\n",
                        );
                        if wsl_localhost {
                            out.push_str("# From the Windows host: use this distribution's address instead of localhost\n");
                            out.push_str(
                                "#   (hostname -I) unless WSL networking is set to mirrored.\n",
                            );
                        }
                    }
                    Entry::Intercept => {
                        out.push_str("# A desktop app's SSH session reads these from the remote\n");
                        out.push_str("# ~/.claude/settings.json: use --format json there.\n");
                    }
                }
                self.push_settings_note(&mut out);
            }
            EnvFormat::Powershell => {
                out.push_str("# Point Claude Code at anthroxy (PowerShell)\n");
                for (name, value) in &self.vars {
                    out.push_str(&format!("$env:{name} = {}\n", powershell_quote(value)));
                }
                self.push_settings_note(&mut out);
            }
            EnvFormat::Json => {
                out.push_str(&serde_json::to_string_pretty(&self.settings()).expect("serializes"));
                out.push('\n');
            }
        }
        out
    }

    /// What `~/.claude/settings.json` needs: the variables under `env`, and
    /// the `modelSettings` fragment when a window reaches the floor.
    pub fn settings(&self) -> serde_json::Map<String, serde_json::Value> {
        let vars = self
            .vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone().into()))
            .collect();
        let mut settings = serde_json::Map::new();
        settings.insert("env".to_owned(), serde_json::Value::Object(vars));
        if let Some(serde_json::Value::Object(model_settings)) = self.model_settings() {
            settings.extend(model_settings);
        }
        settings
    }

    /// The value for `claude --settings`: the `modelSettings` fragment as
    /// compact JSON. `None` when no window reaches the floor.
    pub fn settings_argument(&self) -> Option<String> {
        self.model_settings().map(|settings| settings.to_string())
    }

    /// `{"modelSettings": {<name>: {"autoCompactWindow": <window>}}}`; `None`
    /// when no window reaches the floor.
    fn model_settings(&self) -> Option<serde_json::Value> {
        if self.windows.is_empty() {
            return None;
        }
        let by_name: serde_json::Map<String, serde_json::Value> = self
            .windows
            .iter()
            .map(|(name, window)| {
                (
                    name.clone(),
                    serde_json::json!({ "autoCompactWindow": window }),
                )
            })
            .collect();
        Some(serde_json::json!({ "modelSettings": by_name }))
    }

    /// Comment lines saying where the windows go, then the fragment as one
    /// line of compact JSON, so the whole output can be pasted into a shell
    /// and the line copied whole.
    fn push_settings_note(&self, out: &mut String) {
        let Some(settings) = self.model_settings() else {
            return;
        };
        out.push_str(
            "# Claude Code reads each model's window from its settings. `anthroxy claude`\n",
        );
        out.push_str(
            "# passes them with --settings; elsewhere merge this into ~/.claude/settings.json:\n",
        );
        out.push_str(&format!("# {settings}\n"));
    }
}

/// Single quotes make every byte literal in a POSIX shell; only the quote
/// itself has to leave and re-enter them.
fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// PowerShell single quotes are literal too, with a doubled quote for one.
fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A bare IPv6 literal only reads as a host once it is bracketed; anything
/// else, brackets included, is already what the user meant.
fn bracket_ipv6(host: &str) -> String {
    match host.parse::<Ipv6Addr>() {
        Ok(v6) => format!("[{v6}]"),
        Err(_) => host.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(listen: &str) -> Config {
        let text = format!(
            "[server]\nlisten = \"{listen}\"\ntoken = \"tok\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m1\"\nbackend = \"a\"\n[[models]]\nid = \"m2\"\nbackend = \"a\"\n[routing]\ndefault_model = \"m2\"\n"
        );
        Config::parse(&text, |_| None).unwrap()
    }

    /// Models declaring 1000000, 262144 (with an alias) and 32768 tokens, and
    /// one declaring none.
    fn windowed() -> Config {
        let text = "[server]\nlisten = \"127.0.0.1:8787\"\ntoken = \"tok\"\n[backends.a]\nurl = \"http://a\"\n\
            [[models]]\nid = \"big\"\nbackend = \"a\"\ncontext_window = 1000000\n\
            [[models]]\nid = \"mid\"\nbackend = \"a\"\naliases = [\"claude-haiku-4-5\"]\ncontext_window = 262144\n\
            [[models]]\nid = \"small\"\nbackend = \"a\"\ncontext_window = 32768\n\
            [[models]]\nid = \"bare\"\nbackend = \"a\"\n";
        Config::parse(text, |_| None).unwrap()
    }

    fn render_for(config: &Config, explicit: Option<&str>, format: EnvFormat) -> String {
        let host = host(config, explicit);
        ClientEnv::gateway(config, &base_url(config, &host))
            .unwrap()
            .render(format, false)
    }

    #[test]
    fn the_intercept_proxy_is_localhost_when_the_listener_binds_every_interface() {
        let proxy = |listen: &str| {
            let text = format!(
                "[server]\ntoken = \"t\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m\"\nbackend = \"a\"\n[intercept]\nlisten = \"{listen}\"\n"
            );
            let config = Config::parse(&text, |_| None).unwrap();
            ClientEnv::intercept(&config).unwrap().vars()[0].1.clone()
        };
        assert_eq!(proxy("0.0.0.0:8788"), "http://localhost:8788");
        assert_eq!(proxy("[::]:8788"), "http://localhost:8788");
        assert_eq!(proxy("192.168.1.21:8788"), "http://192.168.1.21:8788");
        assert_eq!(proxy("[::1]:8788"), "http://[::1]:8788");
    }

    #[test]
    fn the_launcher_names_a_file_only_off_the_default_and_quotes_it() {
        assert_eq!(launcher(None, false), "anthroxy claude");
        assert_eq!(
            launcher(Some(&super::super::default_path()), true),
            "anthroxy claude --intercept"
        );
        assert_eq!(
            launcher(Some(std::path::Path::new("/srv/it's here/a.toml")), false),
            r"anthroxy --config '/srv/it'\''s here/a.toml' claude"
        );
    }

    #[test]
    fn gateway_names_hold_every_variable_the_gateway_sets() {
        for (name, _) in ClientEnv::gateway(&windowed(), "http://x").unwrap().vars() {
            assert!(GATEWAY_NAMES.contains(name), "{name}");
        }
    }

    #[test]
    fn the_assumed_window_is_the_largest_declared_one_in_every_format() {
        let config = windowed();
        let sh = render_for(&config, None, EnvFormat::Sh);
        assert!(
            sh.contains(
                "export CLAUDE_CODE_MAX_CONTEXT_TOKENS='1000000'\nexport ANTHROPIC_MODEL='big'\n"
            ),
            "{sh}"
        );
        let powershell = render_for(&config, None, EnvFormat::Powershell);
        assert!(
            powershell.contains("$env:CLAUDE_CODE_MAX_CONTEXT_TOKENS = '1000000'\n"),
            "{powershell}"
        );
        let json: serde_json::Value =
            serde_json::from_str(&render_for(&config, None, EnvFormat::Json)).unwrap();
        assert_eq!(json["env"]["CLAUDE_CODE_MAX_CONTEXT_TOKENS"], "1000000");
    }

    #[test]
    fn a_window_below_100000_still_sets_the_assumed_window() {
        let text = "[server]\ntoken = \"t\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m\"\nbackend = \"a\"\ncontext_window = 32768\n";
        let config = Config::parse(text, |_| None).unwrap();
        let sh = render_for(&config, None, EnvFormat::Sh);
        assert!(
            sh.contains("export CLAUDE_CODE_MAX_CONTEXT_TOKENS='32768'\n"),
            "{sh}"
        );
    }

    #[test]
    fn without_a_declared_window_there_is_neither_the_assumed_window_nor_the_fragment() {
        let config = config("127.0.0.1:8787");
        for format in [EnvFormat::Sh, EnvFormat::Powershell, EnvFormat::Json] {
            let out = render_for(&config, None, format);
            assert!(!out.contains("CLAUDE_CODE_MAX_CONTEXT_TOKENS"), "{out}");
            assert!(!out.contains("modelSettings"), "{out}");
        }
    }

    /// The `modelSettings` object of the JSON format.
    fn fragment(config: &Config) -> serde_json::Value {
        let json: serde_json::Value =
            serde_json::from_str(&render_for(config, None, EnvFormat::Json)).unwrap();
        json["modelSettings"].clone()
    }

    #[test]
    fn the_fragment_names_the_id_and_every_alias_in_configuration_order() {
        let fragment = fragment(&windowed());
        let names: Vec<&str> = fragment
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(names, ["big", "mid", "claude-haiku-4-5"]);
        assert_eq!(
            fragment["big"],
            serde_json::json!({"autoCompactWindow": 1000000})
        );
        assert_eq!(fragment["mid"]["autoCompactWindow"], 262144);
        assert_eq!(fragment["claude-haiku-4-5"]["autoCompactWindow"], 262144);
    }

    #[test]
    fn a_window_below_100000_is_left_out_of_the_fragment() {
        let windowed = fragment(&windowed());
        assert!(windowed.get("small").is_none(), "{windowed}");
        assert!(windowed.get("bare").is_none(), "{windowed}");
        let text = "[server]\ntoken = \"t\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m\"\nbackend = \"a\"\ncontext_window = 99999\n[[models]]\nid = \"n\"\nbackend = \"a\"\ncontext_window = 100000\n";
        let edge = fragment(&Config::parse(text, |_| None).unwrap());
        assert_eq!(
            edge,
            serde_json::json!({"n": {"autoCompactWindow": 100000}})
        );
    }

    #[test]
    fn the_shell_formats_carry_the_fragment_as_one_comment_line_of_json() {
        let config = windowed();
        let expected = serde_json::json!({"modelSettings": fragment(&config)});
        for format in [EnvFormat::Sh, EnvFormat::Powershell] {
            let out = render_for(&config, None, format);
            let line = out
                .lines()
                .find_map(|line| line.strip_prefix("# {"))
                .unwrap_or_else(|| panic!("no fragment line in {out}"));
            let json: serde_json::Value = serde_json::from_str(&format!("{{{line}")).unwrap();
            assert_eq!(json, expected, "{out}");
            assert!(out.contains("~/.claude/settings.json"), "{out}");
        }
    }

    #[test]
    fn the_shell_output_with_the_fragment_runs_as_it_is() {
        let out = render_for(&windowed(), None, EnvFormat::Sh);
        let ran = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{out}printf %s \"$ANTHROPIC_MODEL\""))
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&ran.stdout), "big");
    }

    #[test]
    fn the_intercept_entry_carries_the_windows_and_no_gateway_variable() {
        let text = "[server]\ntoken = \"t\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m\"\naliases = [\"n\"]\nbackend = \"a\"\ncontext_window = 262144\n[[models]]\nid = \"small\"\nbackend = \"a\"\ncontext_window = 32768\n[intercept]\nlisten = \"127.0.0.1:8788\"\n";
        let env = ClientEnv::intercept(&Config::parse(text, |_| None).unwrap()).unwrap();
        let fragment = serde_json::json!({"modelSettings": {
            "m": {"autoCompactWindow": 262144},
            "n": {"autoCompactWindow": 262144}
        }});

        let json: serde_json::Value =
            serde_json::from_str(&env.render(EnvFormat::Json, false)).unwrap();
        assert_eq!(json["modelSettings"], fragment["modelSettings"]);
        for format in [EnvFormat::Sh, EnvFormat::Powershell] {
            let out = env.render(format, false);
            assert!(out.contains(&format!("# {fragment}\n")), "{out}");
        }
        for name in GATEWAY_NAMES {
            assert!(env.vars().iter().all(|(set, _)| *set != name), "{name}");
        }
        assert_eq!(env.settings_argument(), Some(fragment.to_string()));
    }

    #[test]
    fn the_intercept_entry_is_variables_alone_without_a_window() {
        let text = "[server]\ntoken = \"t\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m\"\nbackend = \"a\"\n[intercept]\nlisten = \"127.0.0.1:8788\"\n";
        let env = ClientEnv::intercept(&Config::parse(text, |_| None).unwrap()).unwrap();
        for format in [EnvFormat::Sh, EnvFormat::Powershell, EnvFormat::Json] {
            let out = env.render(format, false);
            assert!(!out.contains("modelSettings"), "{out}");
        }
        assert_eq!(env.settings_argument(), None);
    }

    #[test]
    fn the_settings_argument_is_the_fragment_as_compact_json() {
        let declared = windowed();
        let argument = ClientEnv::gateway(&declared, "http://x")
            .unwrap()
            .settings_argument()
            .unwrap();
        assert!(!argument.contains(['\n', ' ']), "{argument}");
        let parsed: serde_json::Value = serde_json::from_str(&argument).unwrap();
        assert_eq!(
            parsed,
            serde_json::json!({"modelSettings": fragment(&declared)})
        );
        let bare = ClientEnv::gateway(&config("127.0.0.1:8787"), "http://x").unwrap();
        assert_eq!(bare.settings_argument(), None);
    }

    #[test]
    fn sh_output_uses_localhost_for_unspecified_bind() {
        let out = render_for(&config("0.0.0.0:8787"), None, EnvFormat::Sh);
        assert!(
            out.contains("export ANTHROPIC_BASE_URL='http://localhost:8787'\n"),
            "{out}"
        );
        assert!(out.contains("export ANTHROPIC_AUTH_TOKEN='tok'\n"));
        assert!(out.contains("export CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY='1'\n"));
        assert!(
            out.contains("export ANTHROPIC_MODEL='m2'\n"),
            "default model wins"
        );
    }

    const ENFORCEMENT: &str = "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT";

    /// Whether the gateway's variables for `config`, and each format, set
    /// [`ENFORCEMENT`] to `1`, failing when they disagree.
    fn turns_off_enforcement(config: &Config) -> bool {
        let env = ClientEnv::gateway(config, "http://x").unwrap();
        let set = env.vars().contains(&(ENFORCEMENT, "1".to_owned()));
        let sh = env.render(EnvFormat::Sh, false);
        assert_eq!(
            sh.contains(&format!("export {ENFORCEMENT}='1'\n")),
            set,
            "{sh}"
        );
        let powershell = env.render(EnvFormat::Powershell, false);
        assert_eq!(
            powershell.contains(&format!("$env:{ENFORCEMENT} = '1'\n")),
            set,
            "{powershell}"
        );
        let json: serde_json::Value =
            serde_json::from_str(&env.render(EnvFormat::Json, false)).unwrap();
        assert_eq!(json["env"].get(ENFORCEMENT).is_some(), set, "{json}");
        if !set {
            assert!(!sh.contains(ENFORCEMENT), "{sh}");
            assert!(!powershell.contains(ENFORCEMENT), "{powershell}");
        }
        set
    }

    #[test]
    fn without_a_declared_window_every_format_turns_off_the_unknown_model_window() {
        assert!(turns_off_enforcement(&config("0.0.0.0:8787")));
    }

    #[test]
    fn a_window_of_100000_or_more_leaves_the_unknown_model_window_enforced() {
        assert!(!turns_off_enforcement(&windowed()));
        let text = "[server]\ntoken = \"t\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m\"\nbackend = \"a\"\ncontext_window = 100000\n";
        assert!(!turns_off_enforcement(
            &Config::parse(text, |_| None).unwrap()
        ));
    }

    #[test]
    fn windows_all_below_100000_still_turn_off_the_unknown_model_window() {
        let text = "[server]\ntoken = \"t\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m\"\nbackend = \"a\"\ncontext_window = 99999\n[[models]]\nid = \"n\"\nbackend = \"a\"\ncontext_window = 32768\n";
        assert!(turns_off_enforcement(
            &Config::parse(text, |_| None).unwrap()
        ));
    }

    #[test]
    fn v1_auth_none_omits_the_auth_token() {
        let text = "[server]\nlisten = \"127.0.0.1:8787\"\ntoken = \"tok\"\nv1_auth = \"none\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m1\"\nbackend = \"a\"\n";
        let config = Config::parse(text, |_| None).unwrap();
        let out = render_for(&config, None, EnvFormat::Sh);
        assert!(
            out.contains("export ANTHROPIC_BASE_URL='http://127.0.0.1:8787'\n"),
            "{out}"
        );
        assert!(!out.contains("ANTHROPIC_AUTH_TOKEN"), "{out}");
        assert!(out.contains("export CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY='1'\n"));
        assert!(out.contains("export ANTHROPIC_MODEL='m1'\n"), "{out}");
    }

    #[test]
    fn values_survive_the_shell_and_powershell_syntax() {
        let text = "[server]\nlisten = \"127.0.0.1:1\"\ntoken = \"a\\\"b$c'd\"\n[backends.a]\nurl = \"http://a\"\n[[models]]\nid = \"m1\"\nbackend = \"a\"\n";
        let config = Config::parse(text, |_| None).unwrap();

        let out = render_for(&config, None, EnvFormat::Sh);
        let line = out
            .lines()
            .find(|l| l.starts_with("export ANTHROPIC_AUTH_TOKEN="))
            .unwrap();
        let echoed = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{line}; printf %s \"$ANTHROPIC_AUTH_TOKEN\""))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&echoed.stdout),
            config.server.token.resolve().unwrap(),
            "{line}"
        );

        let out = render_for(&config, None, EnvFormat::Powershell);
        assert!(
            out.contains("$env:ANTHROPIC_AUTH_TOKEN = 'a\"b$c''d'"),
            "{out}"
        );
    }

    #[test]
    fn an_ipv6_host_is_bracketed_wherever_it_came_from() {
        let out = render_for(&config("[::1]:8787"), None, EnvFormat::Sh);
        assert!(
            out.contains("export ANTHROPIC_BASE_URL='http://[::1]:8787'"),
            "{out}"
        );
        let out = render_for(&config("0.0.0.0:8787"), Some("::1"), EnvFormat::Sh);
        assert!(
            out.contains("export ANTHROPIC_BASE_URL='http://[::1]:8787'"),
            "{out}"
        );
        let out = render_for(&config("0.0.0.0:8787"), Some("[::1]"), EnvFormat::Sh);
        assert!(
            out.contains("export ANTHROPIC_BASE_URL='http://[::1]:8787'"),
            "{out}"
        );
    }

    #[test]
    fn explicit_host_and_bound_ip_are_used() {
        let out = render_for(&config("192.168.1.5:9000"), None, EnvFormat::Powershell);
        assert!(
            out.contains("$env:ANTHROPIC_BASE_URL = 'http://192.168.1.5:9000'\n"),
            "{out}"
        );
        let out = render_for(&config("0.0.0.0:8787"), Some("wsl.local"), EnvFormat::Json);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["env"]["ANTHROPIC_BASE_URL"], "http://wsl.local:8787");
        assert_eq!(value["env"]["ANTHROPIC_MODEL"], "m2");
    }

    #[test]
    fn the_windows_host_note_is_for_the_shell_only() {
        let config = config("0.0.0.0:8787");
        let env = ClientEnv::gateway(&config, "http://localhost:8787").unwrap();
        assert!(
            env.render(EnvFormat::Sh, true)
                .contains("From the Windows host")
        );
        assert!(
            !env.render(EnvFormat::Sh, false)
                .contains("From the Windows host")
        );
        assert!(
            !env.render(EnvFormat::Powershell, true)
                .contains("From the Windows host")
        );
    }
}
