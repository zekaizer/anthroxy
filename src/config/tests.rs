use std::time::Duration;

use super::*;
use crate::openai::SystemPlacement;

const MINIMAL: &str = r#"
[server]
token = "secret"

[backends.local]
url = "http://127.0.0.1:1234"

[[models]]
id = "gemma"
backend = "local"
"#;

fn no_env(_: &str) -> Option<String> {
    None
}

fn parse(text: &str) -> Result<Config, ConfigError> {
    Config::parse(text, no_env)
}

fn problems(text: &str) -> Vec<String> {
    match parse(text) {
        Err(ConfigError::Invalid(p)) => p,
        other => panic!("expected validation failure, got {other:?}"),
    }
}

#[test]
fn minimal_config_applies_defaults() {
    let c = parse(MINIMAL).unwrap();
    assert_eq!(c.server.listen, "0.0.0.0:8787".parse().unwrap());
    assert_eq!(c.server.max_body_bytes, 64 * 1024 * 1024);
    assert_eq!(c.logging.level, "info");
    assert_eq!(c.logging.format, LogFormat::Text);
    assert_eq!(c.upstream.retries, 2);
    assert_eq!(c.upstream.connect_timeout, Duration::from_secs(10));
    assert_eq!(c.upstream.non_stream_timeout, Duration::from_secs(900));
    assert_eq!(
        c.upstream.stream_first_byte_timeout,
        Duration::from_secs(300)
    );
    assert_eq!(c.upstream.stream_idle_timeout, Duration::from_secs(60));
    assert!(matches!(
        c.backends["local"].credential,
        CredentialConfig::None
    ));
    assert_eq!(c.models[0].upstream_model, None);
    assert_eq!(c.routing.default_model, None);
    assert_eq!(c.logging.body_retention, Duration::from_secs(7 * 24 * 3600));
    assert!(c.stats.enabled);
    assert_eq!(c.stats.dir, StatsConfig::default_dir());
    assert!(c.stats.dir.ends_with("anthroxy/stats"));
    assert_eq!(c.stats.retention, Duration::from_secs(90 * 24 * 3600));
}

#[test]
fn stats_can_be_moved_turned_off_and_kept_forever() {
    let text = MINIMAL.to_owned()
        + "\n[stats]\nenabled = false\ndir = \"~/stats-here\"\nretention = \"0s\"\n";
    let c = parse(&text).unwrap();
    assert!(!c.stats.enabled);
    assert_eq!(c.stats.retention, Duration::ZERO);
    if let Some(home) = dirs::home_dir() {
        assert_eq!(
            c.stats.dir,
            home.join("stats-here"),
            "`~` is the home directory"
        );
    }
    let unknown = MINIMAL.to_owned() + "\n[stats]\nkeep = true\n";
    assert!(matches!(parse(&unknown), Err(ConfigError::Parse(_))));
}

#[test]
fn body_retention_accepts_zero() {
    let text = MINIMAL.to_owned() + "\n[logging]\nbody_retention = \"0s\"\n";
    assert_eq!(parse(&text).unwrap().logging.body_retention, Duration::ZERO);
}

#[test]
fn full_config_round_trips_every_field() {
    let text = r#"
[server]
listen = "127.0.0.1:9000"
token = "t"
max_body_bytes = "8MiB"

[logging]
level = "debug"
format = "json"
body_dir = "/tmp/bodies"

[upstream]
connect_timeout = "3s"
non_stream_timeout = "10m"
stream_first_byte_timeout = "2m"
stream_idle_timeout = "30s"
retries = 1
retry_backoff = "50ms"
retry_on_status = [502, 503]
ca_certificate = "/etc/ssl/corp-root.pem"

[backends.claude]
url = "https://api.anthropic.com/"
credential = { kind = "command", command = "echo tok", output = "json", refresh = "1m", timeout = "2s" }
anthropic_beta = ["oauth-2025-04-20"]
headers = { "x-extra" = "1" }

[backends.vllm]
url = "http://10.0.0.2:8000"
credential = { kind = "static", value = "k", header = "x_api_key" }
drop_fields = ["context_management", "metadata.user_id"]

[[models]]
id = "opus"
backend = "claude"
upstream_model = "claude-opus-5"
display_name = "Opus via OAuth"
aliases = ["claude-opus-5", "big"]

[[models]]
id = "qwen"
backend = "vllm"

[routing]
default_model = "qwen"
"#;
    let c = parse(text).unwrap();
    assert_eq!(c.server.max_body_bytes, 8 * 1024 * 1024);
    assert_eq!(c.logging.format, LogFormat::Json);
    assert_eq!(
        c.logging.body_dir.as_deref(),
        Some(std::path::Path::new("/tmp/bodies"))
    );
    assert_eq!(c.upstream.non_stream_timeout, Duration::from_secs(600));
    assert_eq!(
        c.upstream.stream_first_byte_timeout,
        Duration::from_secs(120)
    );
    assert_eq!(c.upstream.stream_idle_timeout, Duration::from_secs(30));
    assert_eq!(c.upstream.retry_on_status, vec![502, 503]);
    assert_eq!(
        c.upstream.ca_certificate.as_deref(),
        Some(std::path::Path::new("/etc/ssl/corp-root.pem"))
    );
    match &c.backends["claude"].credential {
        CredentialConfig::Command {
            command,
            output,
            refresh,
            timeout,
            header,
        } => {
            assert_eq!(command, "echo tok");
            assert_eq!(*output, CommandOutput::Json);
            assert_eq!(*refresh, Duration::from_secs(60));
            assert_eq!(*timeout, Duration::from_secs(2));
            assert_eq!(*header, CredentialHeader::bearer());
        }
        other => panic!("{other:?}"),
    }
    match &c.backends["vllm"].credential {
        CredentialConfig::Static { header, .. } => {
            assert_eq!(*header, CredentialHeader::x_api_key())
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        c.backends["vllm"].drop_fields,
        ["context_management", "metadata.user_id"]
    );
    assert!(c.backends["claude"].drop_fields.is_empty());
    // Trailing slash is dropped so path concatenation is unambiguous.
    assert_eq!(c.backends["claude"].url, "https://api.anthropic.com");
    assert_eq!(c.models[0].aliases, vec!["claude-opus-5", "big"]);
    assert_eq!(c.routing.default_model.as_deref(), Some("qwen"));
}

#[test]
fn command_output_defaults_to_text() {
    let text = MINIMAL.replace(
        "url = \"http://127.0.0.1:1234\"",
        "url = \"http://127.0.0.1:1234\"\ncredential = { kind = \"command\", command = \"echo tok\" }",
    );
    match &parse(&text).unwrap().backends["local"].credential {
        CredentialConfig::Command { output, .. } => assert_eq!(*output, CommandOutput::Text),
        other => panic!("{other:?}"),
    }
}

fn with_local_credential(credential: &str) -> String {
    MINIMAL.replace(
        "url = \"http://127.0.0.1:1234\"",
        &format!("url = \"http://127.0.0.1:1234\"\ncredential = {credential}"),
    )
}

#[test]
fn credential_header_accepts_a_custom_name_and_scheme() {
    let text =
        with_local_credential(r#"{ kind = "static", value = "k", header = { name = "Api-Key" } }"#);
    match &parse(&text).unwrap().backends["local"].credential {
        CredentialConfig::Static { header, .. } => {
            assert_eq!(header.name.as_str(), "api-key");
            assert_eq!(header.scheme, None);
        }
        other => panic!("{other:?}"),
    }

    let text = with_local_credential(
        r#"{ kind = "env", name = "K", header = { name = "authorization", scheme = "Token" } }"#,
    );
    match &parse(&text).unwrap().backends["local"].credential {
        CredentialConfig::Env { header, .. } => assert_eq!(
            *header,
            CredentialHeader::custom("authorization", Some("Token".into())).unwrap()
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn credential_header_rejects_other_forms() {
    for (header, needle) in [
        (r#""basic""#, "bearer"),
        (r#"{ name = "bad header" }"#, "header name"),
        (r#"{ name = "x", scheme = "two words" }"#, "single word"),
        (r#"{ name = "x", schema = "Bearer" }"#, "unknown field"),
        (r#"{ scheme = "Bearer" }"#, "missing field"),
    ] {
        let text = with_local_credential(&format!(
            r#"{{ kind = "static", value = "k", header = {header} }}"#
        ));
        let err = parse(&text).err().unwrap().to_string();
        assert!(err.contains(needle), "{header}: {err}");
    }
}

#[test]
fn unknown_field_is_a_syntax_error() {
    let text = MINIMAL.replace(
        "token = \"secret\"",
        "token = \"secret\"\nlisten_addr = \"x\"",
    );
    let err = parse(&text).unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)), "{err}");
    assert!(err.to_string().contains("listen_addr"), "{err}");
}

#[test]
fn a_token_can_name_the_variable_that_holds_it() {
    let text = MINIMAL.replace(
        "\"secret\"",
        r#"{ kind = "env", name = "ANTHROXY_TEST_TOKEN_UNSET" }"#,
    );
    let c = Config::parse(&text, |_| None).expect("a missing variable does not stop a load");
    assert_eq!(
        c.server.token,
        TokenConfig::Env {
            name: "ANTHROXY_TEST_TOKEN_UNSET".to_owned()
        }
    );
    assert_eq!(
        c.server.token.resolve(),
        Err(EnvSecretError::Missing(
            "ANTHROXY_TEST_TOKEN_UNSET".to_owned()
        ))
    );
    assert_eq!(
        view::masked(&c)["server"]["token"]["name"],
        "ANTHROXY_TEST_TOKEN_UNSET"
    );
}

#[test]
fn a_token_table_is_checked_like_the_rest_of_the_file() {
    let with = |token: &str| MINIMAL.replace("\"secret\"", token);
    for (token, needle) in [
        (r#"{ kind = "file", name = "K" }"#, "file"),
        (r#"{ name = "K" }"#, "kind"),
        (r#"{ kind = "env" }"#, "name"),
        (
            r#"{ kind = "env", name = "K", header = "bearer" }"#,
            "header",
        ),
    ] {
        let err = Config::parse(&with(token), |_| None)
            .unwrap_err()
            .to_string();
        assert!(err.contains(needle), "{token}: {err}");
    }
    let err = Config::parse(&with(r#"{ kind = "env", name = " " }"#), |_| None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("server.token.name"), "{err}");
}

#[test]
fn env_expansion_resolves_and_escapes() {
    let lookup = |name: &str| match name {
        "TOKEN" => Some("from-env".to_owned()),
        _ => None,
    };
    let text = MINIMAL.replace("\"secret\"", "\"${TOKEN}\"")
        + "\n[backends.local.headers]\nx-literal = \"$${HOME}\"\n";
    let c = Config::parse(&text, lookup).unwrap();
    assert_eq!(c.server.token.resolve().unwrap(), "from-env");
    assert_eq!(c.backends["local"].headers["x-literal"], "${HOME}");
}

#[test]
fn env_expansion_reports_missing_variable() {
    let text = MINIMAL.replace("\"secret\"", "\"${NOPE}\"");
    let err = parse(&text).unwrap_err();
    assert!(
        matches!(err, ConfigError::MissingEnv(ref n) if n == "NOPE"),
        "{err}"
    );
}

#[test]
fn env_expansion_ignores_comments_and_keys() {
    let text = r#"
# a comment mentioning ${NOT_SET}
[server]
token = "t"

[backends."b-${LITERAL_KEY}"]
url = "http://x"

[[models]]
id = "m"
backend = "b-$${LITERAL_KEY}"
"#;
    let c = parse(text).unwrap();
    assert!(c.backends.contains_key("b-${LITERAL_KEY}"));
}

#[test]
fn env_expansion_leaves_bare_dollar_alone() {
    let text = MINIMAL.to_owned() + "\n[backends.local.headers]\nx = \"cost $5 and $x\"\n";
    let c = parse(&text).unwrap();
    assert_eq!(c.backends["local"].headers["x"], "cost $5 and $x");
}

#[test]
fn backend_url_carries_no_query_or_fragment() {
    // The request path is appended verbatim, so anything after it silently
    // lands in the wrong place.
    for url in ["http://h/v1?beta=1", "http://h/v1#frag", "http://h?x=1"] {
        let text = MINIMAL.replace("http://127.0.0.1:1234", url);
        let p = problems(&text);
        assert!(
            p.iter().any(|m| m.contains("backends.local.url")),
            "{url} accepted: {p:?}"
        );
    }

    let text = MINIMAL.replace("http://127.0.0.1:1234", "http://h/openai/v1");
    let c = parse(&text).expect("a path prefix is what the request path extends");
    assert_eq!(c.backends["local"].url, "http://h/openai/v1");
}

#[test]
fn backend_headers_cannot_take_over_the_connection() {
    for header in [
        "content-length",
        "Transfer-Encoding",
        "connection",
        "upgrade",
    ] {
        let text = format!("{MINIMAL}\n[backends.local.headers]\n\"{header}\" = \"x\"\n");
        let p = problems(&text);
        assert!(
            p.iter().any(|m| m.contains("backends.local.headers")),
            "{header} accepted: {p:?}"
        );
    }
    // A backend that wants a different Host still may have one.
    let text = format!("{MINIMAL}\n[backends.local.headers]\nhost = \"api.internal\"\n");
    assert!(parse(&text).is_ok());
}

#[test]
fn a_backend_header_may_read_the_client_request() {
    let text = format!(
        "{MINIMAL}\n[backends.local.headers]\n\"x-session-id\" = \"cc-{{header:x-claude-code-session-id}}\"\n"
    );
    let c = parse(&text).unwrap();
    assert_eq!(
        c.backends["local"].headers["x-session-id"], "cc-{header:x-claude-code-session-id}",
        "kept as written: it is filled in per request"
    );
}

#[test]
fn a_backend_header_placeholder_must_be_one_the_router_can_fill() {
    let text = format!(
        r#"{MINIMAL}
[backends.local.headers]
"x-open" = "cc-{{header:x-session"
"x-name" = "{{header:x session}}"
"x-token" = "{{header:Authorization}}"
"x-key" = "{{header:x-api-key}}"
"#
    );
    let joined = problems(&text).join("\n");
    for expected in [
        "backends.local.headers: `x-open`: `{header:` is not closed by `}`",
        "backends.local.headers: `x-name`: a `{header:…}` placeholder does not name a header",
        "backends.local.headers: `x-token`: `{header:authorization}` would send the client's credential to the backend",
        "backends.local.headers: `x-key`: `{header:x-api-key}` would send the client's credential to the backend",
    ] {
        assert!(
            joined.contains(expected),
            "missing `{expected}` in:\n{joined}"
        );
    }
}

#[test]
fn a_backend_header_problem_quotes_none_of_the_value() {
    // A header value may be a key, and what follows `{header:` is part of it.
    let text = format!(
        "{MINIMAL}\n[backends.local.headers]\n\"x-gw-auth\" = '{{header:\"v\", key:\"sk-live-SECRET\"}}'\n"
    );
    let p = problems(&text);
    assert_eq!(
        p,
        ["backends.local.headers: `x-gw-auth`: a `{header:…}` placeholder does not name a header"]
    );
}

#[test]
fn a_header_the_backend_cannot_do_without_takes_no_placeholder() {
    let text = format!(
        "{MINIMAL}\n[backends.local.headers]\n\"Content-Type\" = \"{{header:x-content-type}}\"\n"
    );
    assert_eq!(
        problems(&text),
        [
            "backends.local.headers: `Content-Type` says what the body is; a value read from the client's request may be left out"
        ]
    );
    let text = format!("{MINIMAL}\n[backends.local.headers]\n\"content-type\" = \"text/json\"\n");
    assert!(parse(&text).is_ok(), "a fixed value is always sent");
}

#[test]
fn a_backend_header_must_be_one_the_router_can_send() {
    let text = format!(
        "{MINIMAL}\n[backends.local.headers]\n\"x name\" = \"1\"\n\"Transfer-Encoding\" = \"chunked\"\n\"x-line\" = \"a\\nb\"\n"
    );
    assert_eq!(
        problems(&text),
        [
            "backends.local.headers: `Transfer-Encoding` describes the connection the router makes and cannot be set here",
            "backends.local.headers: `x name` is not a valid header name",
            "backends.local.headers: `x-line` has a value that cannot be sent in a header",
        ]
    );
}

#[test]
fn a_backend_header_cannot_be_set_twice_under_two_spellings() {
    let text = format!(
        "{MINIMAL}\n[backends.local.headers]\n\"X-Session\" = \"{{header:x-a}}\"\n\"x-session\" = \"fixed\"\n\"x-other\" = \"1\"\n"
    );
    let p = problems(&text);
    assert_eq!(
        p,
        ["backends.local.headers: `X-Session` and `x-session` are the same header"]
    );
}

#[test]
fn names_that_are_empty_are_rejected_wherever_they_appear() {
    let cases = [
        ("\n[backends.\"\"]\nurl = \"http://a\"\n", "backends:"),
        (
            "\n[[models]]\nid = \"m2\"\nbackend = \"local\"\nupstream_model = \"\"\n",
            "upstream_model",
        ),
        (
            "\n[[models]]\nid = \"m3\"\nbackend = \"local\"\naliases = [\"\"]\n",
            "aliases",
        ),
    ];
    for (extra, needle) in cases {
        let p = problems(&(MINIMAL.to_owned() + extra));
        assert!(
            p.iter().any(|m| m.contains(needle)),
            "{extra} accepted: {p:?}"
        );
    }
}

#[test]
fn validation_collects_every_problem() {
    let text = r#"
[server]
token = ""

[backends.a]
url = "ftp://nope"
credential = { kind = "command", command = "  " }
headers = { "bad header" = "v" }

[[models]]
id = "m"
backend = "missing"

[[models]]
id = "m"
backend = "a"
aliases = ["m"]

[routing]
default_model = "ghost"

[upstream]
retry_on_status = [42]
"#;
    let p = problems(text);
    let joined = p.join("\n");
    for needle in [
        "server.token",
        "backends.a.url",
        "backends.a.credential.command",
        "bad header",
        "models[0].backend",
        "duplicate",
        "routing.default_model",
        "retry_on_status",
    ] {
        assert!(joined.contains(needle), "missing `{needle}` in:\n{joined}");
    }
}

#[test]
fn validation_requires_a_backend_and_a_model() {
    let p = problems("[server]\ntoken = \"t\"\n");
    let joined = p.join("\n");
    assert!(joined.contains("backend"), "{joined}");
    assert!(joined.contains("model"), "{joined}");
}

#[test]
fn byte_size_accepts_plain_integer_and_units() {
    assert_eq!(byte_size::parse("10").unwrap(), 10);
    assert_eq!(byte_size::parse("2kb").unwrap(), 2_000);
    assert_eq!(byte_size::parse("2 KiB").unwrap(), 2_048);
    assert_eq!(byte_size::parse("1GiB").unwrap(), 1 << 30);
    assert!(byte_size::parse("MiB").is_err());
    assert!(byte_size::parse("3 parsecs").is_err());
    let text = MINIMAL.replace(
        "token = \"secret\"",
        "token = \"secret\"\nmax_body_bytes = 1024",
    );
    assert_eq!(parse(&text).unwrap().server.max_body_bytes, 1024);
}

#[test]
fn load_reports_unreadable_path() {
    let err = Config::load(std::path::Path::new("/definitely/not/here.toml")).unwrap_err();
    assert!(matches!(err, ConfigError::Read { .. }), "{err}");
    assert!(err.to_string().contains("/definitely/not/here.toml"));
}

#[test]
fn validation_rejects_header_values_and_beta_flags_that_cannot_be_sent() {
    let text = r#"
[server]
token = "t"

[backends.a]
url = "http://a"
headers = { "x-ok" = "fine", "x-bad" = "line\nbreak" }
anthropic_beta = ["fine-2026-01-01", "has,comma", "line\nbreak"]

[[models]]
id = "m"
backend = "a"
"#;
    let p = problems(text);
    let joined = p.join("\n");
    assert!(joined.contains("backends.a.headers: `x-bad`"), "{joined}");
    assert!(
        joined.contains("anthropic_beta") && joined.contains("has,comma"),
        "{joined}"
    );
    assert!(joined.contains("line\\nbreak"), "{joined}");
    assert_eq!(p.len(), 3, "{joined}");
}

#[test]
fn validation_rejects_names_that_cannot_travel_in_a_header() {
    let text = r#"
[server]
token = "t"

[backends."line\nbreak"]
url = "http://a"

[[models]]
id = "id\nbreak"
backend = "line\nbreak"
upstream_model = "up\nbreak"
"#;
    let p = problems(text);
    let joined = p.join("\n");
    assert!(joined.contains("backends.line\\nbreak"), "{joined}");
    assert!(joined.contains("models[0].id"), "{joined}");
    assert!(joined.contains("models[0].upstream_model"), "{joined}");
    assert_eq!(p.len(), 3, "{joined}");
}

#[test]
fn set_fields_take_values_of_any_json_shape() {
    let text = format!(
        r#"{MINIMAL}
[backends.local.set_fields]
"extraData.clientVersion" = "${{CLIENT_VERSION}}"
"extraData.sessionId" = "cc-{{header:x-claude-code-session-id}}"
"chat_template_kwargs.enable_thinking" = false
stop_token_ids = [1, 2]
"#
    );
    let c = Config::parse(&text, |name| {
        (name == "CLIENT_VERSION").then(|| "1.2.3".to_owned())
    })
    .unwrap();
    let fields = &c.backends["local"].set_fields;
    assert_eq!(
        fields["extraData.clientVersion"].as_str(),
        Some("1.2.3"),
        "${{NAME}} is expanded at load"
    );
    assert_eq!(
        fields["extraData.sessionId"].as_str(),
        Some("cc-{header:x-claude-code-session-id}"),
        "a placeholder is kept for the request"
    );
    assert_eq!(
        fields["chat_template_kwargs.enable_thinking"].as_bool(),
        Some(false)
    );
    assert_eq!(fields["stop_token_ids"].as_array().unwrap().len(), 2);
    assert!(
        parse(MINIMAL).unwrap().backends["local"]
            .set_fields
            .is_empty()
    );
}

#[test]
fn validation_rejects_unusable_set_fields() {
    let text = r#"
[server]
token = "t"

[backends.a]
url = "http://a"

[backends.a.set_fields]
"ok.field" = "fine"
"a..b" = 1
model = "other"
"stream.x" = true
weight = nan
"who" = "{header:authorization}"
"open" = ["{header:x-session"]
"extra" = 1
"extra.inner" = 2
twice = { over = 1 }
"twice.over" = 2
stream = { options = 1 }

[[models]]
id = "m"
backend = "a"
"#;
    let p = problems(text);
    let joined = p.join("\n");
    for expected in [
        "backends.a.set_fields: `a..b`: the path has an empty segment",
        "backends.a.set_fields: `model`: `model` is read by the router and cannot be set",
        "backends.a.set_fields: `stream.x`: `stream` is read by the router and cannot be set",
        "backends.a.set_fields: `weight`: a number that is not finite has no JSON form",
        "backends.a.set_fields: `who`: `{header:authorization}` would send the client's credential to the backend",
        "backends.a.set_fields: `open`: `{header:` is not closed by `}`",
        "backends.a.set_fields: `extra` and `extra.inner` set the same field",
        "backends.a.set_fields: `twice.over` and `twice.over` set the same field",
        "backends.a.set_fields: `stream.options`: `stream` is read by the router and cannot be set",
    ] {
        assert!(
            joined.contains(expected),
            "missing `{expected}` in:\n{joined}"
        );
    }
    assert_eq!(p.len(), 9, "{joined}");
}

#[test]
fn passthrough_takes_no_set_fields() {
    let text = r#"
[server]
token = "t"
v1_auth = "none"
listen = "127.0.0.1:8787"

[backends.account]
kind = "passthrough"
url = "https://api.anthropic.com"

[backends.account.set_fields]
"metadata.source" = "router"
"#;
    let joined = problems(text).join("\n");
    assert!(
        joined.contains(
            "backends.account: kind = \"passthrough\" relays the request unmodified; drop_fields, set_fields, headers and anthropic_beta are not applied"
        ),
        "{joined}"
    );
}

#[test]
fn validation_rejects_unusable_drop_fields() {
    let text = r#"
[server]
token = "t"

[backends.a]
url = "http://a"
drop_fields = ["context_management", "metadata.user_id", "", "a..b", "model"]

[[models]]
id = "m"
backend = "a"
"#;
    let p = problems(text);
    let joined = p.join("\n");
    assert!(joined.contains("backends.a.drop_fields: `` "), "{joined}");
    assert!(
        joined.contains("backends.a.drop_fields: `a..b` "),
        "{joined}"
    );
    assert!(
        joined.contains("backends.a.drop_fields: `model` is the routing key"),
        "{joined}"
    );
    assert_eq!(p.len(), 3, "{joined}");
}

#[test]
fn models_path_defaults_to_the_anthropic_one_and_takes_an_override() {
    assert_eq!(
        parse(MINIMAL).unwrap().backends["local"].models_path,
        "/v1/models"
    );
    let text = MINIMAL.replace(
        "url = \"http://127.0.0.1:1234\"",
        "url = \"http://127.0.0.1:1234\"\nmodels_path = \"/llm/api/models\"",
    );
    assert_eq!(
        parse(&text).unwrap().backends["local"].models_path,
        "/llm/api/models"
    );
}

#[test]
fn live_models_defaults_off_and_allows_no_model_table() {
    assert!(!parse(MINIMAL).unwrap().backends["local"].live_models);
    let with_flag = MINIMAL.replace(
        "url = \"http://127.0.0.1:1234\"",
        "url = \"http://127.0.0.1:1234\"\nlive_models = true",
    );
    assert!(parse(&with_flag).unwrap().backends["local"].live_models);
    parse(
        r#"
[server]
token = "t"

[backends.grok]
kind = "openai"
url = "https://api.x.ai"
live_models = true
"#,
    )
    .unwrap();
}

#[test]
fn validation_rejects_a_models_path_that_is_not_one() {
    let text = r#"
[server]
token = "t"

[backends.a]
url = "http://a"
models_path = "v1/models"

[backends.b]
url = "http://b"
models_path = "/v1/mo dels"

[[models]]
id = "m"
backend = "a"
"#;
    let p = problems(text);
    let joined = p.join("\n");
    assert!(
        joined.contains("backends.a.models_path: `v1/models` must start with `/`"),
        "{joined}"
    );
    assert!(
        joined.contains("backends.b.models_path: `/v1/mo dels`"),
        "{joined}"
    );
    assert_eq!(p.len(), 2, "{joined}");
}

#[test]
fn validation_rejects_drop_headers_that_cannot_mean_what_they_say() {
    let text = r#"
[server]
token = "t"

[backends.a]
url = "http://a"
drop_headers = ["x-forced", "authorization", "content-type", "*", "@nope", "x header"]
headers = { "x-forced" = "1" }

[[models]]
id = "m"
backend = "a"
"#;
    let p = problems(text);
    let joined = p.join("\n");
    for needle in [
        "backends.a.drop_headers: `x-forced` is set in `headers` for this backend;",
        "backends.a.drop_headers: `authorization` never reaches a backend anyway",
        "backends.a.drop_headers: `content-type` says what the body is",
        "backends.a.drop_headers: `*` matches every header",
        "backends.a.drop_headers: `@nope` is not a preset",
        "backends.a.drop_headers: `x header` is not a header name",
    ] {
        assert!(joined.contains(needle), "{needle} missing from {joined}");
    }
    assert_eq!(p.len(), 6, "{joined}");
}

#[test]
fn a_pattern_that_covers_a_forced_or_required_header_is_rejected_too() {
    let text = r#"
[server]
token = "t"

[backends.a]
url = "http://a"
drop_headers = ["x-*", "content-*"]
headers = { "x-forced" = "1" }

[[models]]
id = "m"
backend = "a"
"#;
    let p = problems(text);
    let joined = p.join("\n");
    assert!(
        joined.contains("backends.a.drop_headers: `x-*` is set in `headers` for this backend"),
        "{joined}"
    );
    assert!(
        joined.contains("backends.a.drop_headers: `content-*` says what the body is"),
        "{joined}"
    );
    // A pattern wide enough to hit several rules is reported against each.
    assert!(
        joined.contains(
            "backends.a.drop_headers: `x-*` never reaches a backend anyway (`x-api-key`)"
        ),
        "{joined}"
    );
    assert!(
        joined.contains(
            "backends.a.drop_headers: `content-*` never reaches a backend anyway (`content-length`)"
        ),
        "{joined}"
    );
    assert_eq!(p.len(), 4, "{joined}");
}

#[test]
fn drop_headers_takes_names_patterns_and_the_preset() {
    let text = MINIMAL.replace(
        "url = \"http://127.0.0.1:1234\"",
        "url = \"http://127.0.0.1:1234\"\ndrop_headers = [\"x-stainless-*\", \"@claude-code\"]",
    );
    assert_eq!(
        parse(&text).unwrap().backends["local"].drop_headers,
        ["x-stainless-*", "@claude-code"]
    );
    assert!(
        parse(MINIMAL).unwrap().backends["local"]
            .drop_headers
            .is_empty()
    );
}

#[test]
fn overrides_are_normalized_like_the_file() {
    let overrides = Overrides {
        listen: Some("127.0.0.1:1".parse().unwrap()),
        body_dir: Some("~/override".into()),
    };
    let c = parse(MINIMAL).unwrap().with_overrides(&overrides).unwrap();
    assert_eq!(c.server.listen, "127.0.0.1:1".parse().unwrap());
    assert_eq!(
        c.logging.body_dir.unwrap(),
        dirs::home_dir().unwrap().join("override")
    );
    let untouched = parse(MINIMAL)
        .unwrap()
        .with_overrides(&Overrides::default())
        .unwrap();
    assert_eq!(untouched.logging.body_dir, None);
}

#[test]
fn ca_certificate_tilde_expands_to_home() {
    let text = MINIMAL.to_owned() + "\n[upstream]\nca_certificate = \"~/corp-root.pem\"\n";
    let c = parse(&text).unwrap();
    assert_eq!(
        c.upstream.ca_certificate.unwrap(),
        dirs::home_dir().unwrap().join("corp-root.pem")
    );
}

#[test]
fn body_dir_tilde_expands_to_home() {
    let text = MINIMAL.to_owned() + "\n[logging]\nbody_dir = \"~/state/bodies\"\n";
    let c = parse(&text).unwrap();
    let home = dirs::home_dir().unwrap();
    assert_eq!(c.logging.body_dir.unwrap(), home.join("state/bodies"));

    let text = MINIMAL.to_owned() + "\n[logging]\nbody_dir = \"/abs/path\"\n";
    assert_eq!(
        parse(&text).unwrap().logging.body_dir.unwrap(),
        std::path::PathBuf::from("/abs/path")
    );
}

#[cfg(unix)]
#[test]
fn a_configuration_open_to_other_accounts_is_reported_with_its_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "").unwrap();
    let chmod = |mode| {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };

    chmod(0o600);
    assert_eq!(open_to_other_accounts(&path), None);
    chmod(0o640);
    assert_eq!(open_to_other_accounts(&path), Some(0o640));
    chmod(0o644);
    assert_eq!(open_to_other_accounts(&path), Some(0o644));
    assert_eq!(
        open_to_other_accounts(&dir.path().join("absent.toml")),
        None,
        "a file that is not there is a problem the loader reports"
    );
}

#[test]
fn a_zero_timeout_is_rejected_where_zero_is_not_no_limit() {
    let text = r#"
[server]
token = "secret"

[upstream]
connect_timeout = "0s"
non_stream_timeout = "0s"
stream_first_byte_timeout = "0s"
stream_idle_timeout = "0s"

[backends.local]
url = "http://127.0.0.1:1234"
credential = { kind = "command", command = "cat token", timeout = "0s" }

[[models]]
id = "gemma"
backend = "local"
"#;
    let problems = problems(text);
    assert_eq!(problems.len(), 5, "{problems:?}");
    for field in [
        "upstream.connect_timeout",
        "upstream.non_stream_timeout",
        "upstream.stream_first_byte_timeout",
        "upstream.stream_idle_timeout",
        "backends.local.credential.timeout",
    ] {
        assert!(problems.iter().any(|p| p.contains(field)), "{problems:?}");
    }

    // `refresh` of zero has a meaning: run the command for every request.
    let text = MINIMAL.to_owned()
        + "\n[backends.local.credential]\nkind = \"command\"\ncommand = \"cat token\"\nrefresh = \"0s\"\n";
    assert!(matches!(
        parse(&text).unwrap().backends["local"].credential,
        CredentialConfig::Command { refresh, .. } if refresh.is_zero()
    ));
}

#[test]
fn backend_kind_defaults_to_anthropic_and_accepts_openai() {
    assert_eq!(
        parse(MINIMAL).unwrap().backends["local"].kind,
        BackendKind::Anthropic
    );
    let text = MINIMAL.replace("[backends.local]", "[backends.local]\nkind = \"openai\"");
    assert_eq!(
        parse(&text).unwrap().backends["local"].kind,
        BackendKind::OpenAi
    );
}

#[test]
fn v1_auth_none_requires_loopback_listen() {
    let p = problems(
        r#"
[server]
listen = "0.0.0.0:8787"
token = "t"
v1_auth = "none"

[backends.local]
url = "http://127.0.0.1:1"

[[models]]
id = "m"
backend = "local"
"#,
    );
    assert!(
        p.iter()
            .any(|s| s.contains("v1_auth") && s.contains("loopback")),
        "{p:?}"
    );
}

#[test]
fn passthrough_requires_v1_auth_none() {
    let text = r#"
[server]
listen = "127.0.0.1:8787"
token = "t"

[backends.account]
kind = "passthrough"
url = "https://api.anthropic.com"
"#;
    let joined = problems(text).join("\n");
    assert!(
        joined.contains("kind = \"passthrough\" requires server.v1_auth = \"none\""),
        "{joined}"
    );
}

#[test]
fn passthrough_backend_allows_no_models_table() {
    let c = parse(
        r#"
[server]
listen = "127.0.0.1:8787"
token = "t"
v1_auth = "none"

[backends.account]
kind = "passthrough"
url = "https://api.anthropic.com"
"#,
    )
    .unwrap();
    assert_eq!(c.server.v1_auth, V1Auth::None);
    assert_eq!(c.backends["account"].kind, BackendKind::Passthrough);
    assert!(c.models.is_empty());
}

#[test]
fn passthrough_rejects_a_models_entry_and_a_second_passthrough() {
    let p = problems(
        r#"
[server]
listen = "127.0.0.1:8787"
token = "t"

[backends.account]
kind = "passthrough"
url = "https://api.anthropic.com"

[backends.other]
kind = "passthrough"
url = "https://example.com"

[[models]]
id = "m"
backend = "account"
"#,
    );
    let joined = p.join("\n");
    assert!(joined.contains("at most one"), "{joined}");
    assert!(joined.contains("passthrough"), "{joined}");
}

#[test]
fn passthrough_rejects_a_backend_credential() {
    let p = problems(
        r#"
[server]
listen = "127.0.0.1:8787"
token = "t"

[backends.account]
kind = "passthrough"
url = "https://api.anthropic.com"
credential = { kind = "static", value = "sk" }
"#,
    );
    assert!(
        p.iter()
            .any(|s| s.contains("credential") && s.contains("passthrough")),
        "{p:?}"
    );
}

#[test]
fn backend_kind_rejects_unknown_values() {
    let text = MINIMAL.replace("[backends.local]", "[backends.local]\nkind = \"responses\"");
    let error = parse(&text).unwrap_err();
    assert!(matches!(error, ConfigError::Parse(_)), "{error:?}");
    assert!(error.to_string().contains("responses"), "{error}");
}

#[test]
fn a_credential_command_keeps_its_env_references_for_run_time() {
    let text = r#"
[server]
token = "${TOKEN}"

[backends.a]
url = "http://a"
credential = { kind = "command", command = "vault read -token=${SECRET} x" }

[[models]]
id = "m"
backend = "a"
"#;
    let lookup = |name: &str| match name {
        "TOKEN" => Some("t".to_owned()),
        "SECRET" => Some("s".to_owned()),
        _ => None,
    };
    let c = Config::parse(text, lookup).unwrap();
    assert_eq!(c.server.token.resolve().unwrap(), "t");
    match &c.backends["a"].credential {
        CredentialConfig::Command { command, .. } => {
            assert_eq!(command, "vault read -token=${SECRET} x")
        }
        other => panic!("{other:?}"),
    }
    let missing = Config::parse(text, |name: &str| (name == "TOKEN").then(|| "t".to_owned()))
        .err()
        .unwrap();
    assert!(
        matches!(missing, ConfigError::MissingEnv(ref n) if n == "SECRET"),
        "{missing}"
    );
}

#[test]
fn a_problem_never_spans_lines_whatever_the_value() {
    let text = "[server]\ntoken = \"t\"\n\n[backends.\"a\\nb\"]\nurl = \"http://a\"\nheaders = { \"x\\ny\" = \"v\" }\ndrop_fields = [\"p\\n.q\"]\n\n[[models]]\nid = \"m\"\nbackend = \"z\\nz\"\naliases = [\"a\\nb\", \"a\\nb\"]\n\n[routing]\ndefault_model = \"d\\nd\"\n";
    let p = problems(text);
    assert!(p.len() >= 4, "{p:?}");
    for problem in &p {
        assert!(!problem.contains('\n'), "{problem:?}");
    }
}

#[test]
fn mid_conversation_system_parses_and_is_absent_when_left_out() {
    let text = r#"
[server]
token = "t"

[backends.a]
kind = "openai"
url = "http://a"
mid_conversation_system = "merge"

[backends.b]
kind = "openai"
url = "http://b"

[[models]]
id = "m"
backend = "a"
"#;
    let c: Config = toml::from_str(text).unwrap();
    assert_eq!(
        c.backends["a"].mid_conversation_system,
        Some(SystemPlacement::Merge)
    );
    assert_eq!(
        c.backends["b"].mid_conversation_system, None,
        "left for a preset to say"
    );
}

#[test]
fn keep_may_be_written_on_a_backend_of_any_kind() {
    let text = MINIMAL.replace(
        "url = \"http://127.0.0.1:1234\"",
        "url = \"http://127.0.0.1:1234\"\nmid_conversation_system = \"keep\"",
    );
    let c = parse(&text).unwrap();
    assert_eq!(
        c.backends["local"].mid_conversation_system,
        Some(SystemPlacement::Keep)
    );
}

#[test]
fn a_model_overrides_its_backend_mid_conversation_system() {
    let text = r#"
[server]
token = "t"

[backends.a]
kind = "openai"
url = "http://a"

[[models]]
id = "m"
backend = "a"
mid_conversation_system = "user"

[[models]]
id = "n"
backend = "a"
"#;
    let c: Config = toml::from_str(text).unwrap();
    assert_eq!(
        c.models[0].mid_conversation_system,
        Some(SystemPlacement::User)
    );
    assert_eq!(c.models[1].mid_conversation_system, None);
}

#[test]
fn validation_rejects_a_model_mid_conversation_system_off_openai_backend() {
    let text = r#"
[server]
token = "t"

[backends.a]
url = "http://a"

[[models]]
id = "m"
backend = "a"
mid_conversation_system = "merge"
"#;
    let joined = problems(text).join("\n");
    assert!(
        joined.contains(
            "models[0].mid_conversation_system: applies only to a backend with kind = \"openai\""
        ),
        "{joined}"
    );
}

#[test]
fn validation_rejects_mid_conversation_system_off_openai_backend() {
    let text = r#"
[server]
token = "t"

[backends.a]
url = "http://a"
mid_conversation_system = "merge"

[[models]]
id = "m"
backend = "a"
"#;
    let joined = problems(text).join("\n");
    assert!(
        joined.contains("backends.a.mid_conversation_system: applies only to kind = \"openai\""),
        "{joined}"
    );
}

#[test]
fn validation_rejects_anthropic_beta_on_openai_backend() {
    let text = MINIMAL.replace(
        "[backends.local]",
        "[backends.local]\nkind = \"openai\"\nanthropic_beta = [\"oauth-2025-04-20\"]",
    );
    let p = problems(&text);
    assert_eq!(p.len(), 1, "{p:?}");
    assert!(
        p[0].contains("backends.local.anthropic_beta") && p[0].contains("openai"),
        "{p:?}"
    );
}

fn with_proxy(proxy: &str) -> String {
    MINIMAL.replace(
        "url = \"http://127.0.0.1:1234\"\n",
        &format!("url = \"http://127.0.0.1:1234\"\nproxy = \"{proxy}\"\n"),
    )
}

#[test]
fn a_proxy_is_an_http_or_https_origin() {
    for proxy in [
        "http://proxy.corp:3128",
        "http://proxy.corp:3128/",
        "https://user:p%40ss@proxy.corp",
    ] {
        let c = parse(&with_proxy(proxy)).unwrap_or_else(|e| panic!("{proxy}: {e}"));
        assert_eq!(c.backends["local"].proxy.as_deref(), Some(proxy));
    }
    for proxy in [
        "",
        "proxy.corp:3128",
        "socks5://proxy.corp:1080",
        "http://",
        "http://proxy.corp:3128/path",
        "http://proxy.corp:3128/?x=1",
        "http://proxy.corp:3128/#top",
    ] {
        let p = problems(&with_proxy(proxy));
        assert!(
            p.iter().any(|m| m.contains("backends.local.proxy")),
            "{proxy:?} accepted: {p:?}"
        );
    }
}

#[test]
fn backends_on_one_origin_must_agree_on_the_proxy() {
    let mismatched = with_proxy("http://proxy.corp:3128")
        + "\n[backends.other]\nurl = \"http://127.0.0.1:1234/prefix\"\n";
    let p = problems(&mismatched);
    assert!(
        p.iter()
            .any(|m| m.contains("backends.other.proxy") && m.contains("`local`")),
        "{p:?}"
    );

    let agreed = with_proxy("http://proxy.corp:3128")
        + "\n[backends.other]\nurl = \"http://127.0.0.1:1234/prefix\"\nproxy = \"http://proxy.corp:3128/\"\n";
    assert!(parse(&agreed).is_ok());

    // The default port written out is still the same origin.
    let text = MINIMAL.to_owned()
        + "\n[backends.a]\nurl = \"https://gw.corp\"\nproxy = \"http://proxy.corp:3128\"\n"
        + "\n[backends.b]\nurl = \"https://gw.corp:443\"\n";
    let p = problems(&text);
    assert!(p.iter().any(|m| m.contains("backends.b.proxy")), "{p:?}");

    let text = MINIMAL.to_owned()
        + "\n[backends.a]\nurl = \"https://gw.corp\"\nproxy = \"http://proxy.corp:3128\"\n"
        + "\n[backends.b]\nurl = \"https://gw.corp:8443\"\n";
    assert!(parse(&text).is_ok(), "another port is another origin");
}

const HEADER_COMMAND: &str = r#"
[server]
token = "secret"

[backends.gw]
url = "http://gw"

[backends.gw.header_command]
command = "sign --key=${KEY}"

[backends.gw.header_command.env]
GW_KEY_FILE = "${KEY_FILE}"
GW_SESSION = "cc-{header:x-claude-code-session-id}"

[[models]]
id = "m"
backend = "gw"
"#;

#[test]
fn a_header_command_keeps_its_command_for_the_shell_and_expands_its_env() {
    let lookup = |name: &str| (name == "KEY_FILE").then(|| "/k".to_owned());
    let c = Config::parse(HEADER_COMMAND, lookup).unwrap();
    let command = c.backends["gw"].header_command.as_ref().unwrap();
    assert_eq!(command.command, "sign --key=${KEY}");
    assert_eq!(command.timeout, Duration::from_secs(5));
    assert_eq!(command.env["GW_KEY_FILE"], "/k");
    assert_eq!(
        command.env["GW_SESSION"],
        "cc-{header:x-claude-code-session-id}"
    );
    assert!(
        parse(MINIMAL).unwrap().backends["local"]
            .header_command
            .is_none()
    );
}

#[test]
fn a_header_command_is_checked() {
    let text = HEADER_COMMAND
        .replace("sign --key=${KEY}", " ")
        .replace(
            "[backends.gw.header_command.env]",
            "timeout = \"0s\"\n[backends.gw.header_command.env]\nANTHROXY_URL = \"x\"\n\"1BAD\" = \"x\"\nGW_AUTH = \"{header:authorization}\"",
        )
        .replace("${KEY_FILE}", "/k");
    let problems = problems(&text);
    for expected in [
        "backends.gw.header_command.command must not be empty",
        "backends.gw.header_command.timeout: 0 is not `no limit` here; it kills the command before it can print",
        "backends.gw.header_command.env: `ANTHROXY_URL`: names beginning `ANTHROXY_` are the router's own",
        "backends.gw.header_command.env: `1BAD` is not a variable name",
        "backends.gw.header_command.env: `GW_AUTH`: `{header:authorization}` would send the client's credential to the backend",
    ] {
        assert!(
            problems.iter().any(|p| p == expected),
            "{expected}\n{problems:#?}"
        );
    }
}

#[test]
fn a_passthrough_backend_takes_no_header_command() {
    let text = HEADER_COMMAND
        .replace(
            "url = \"http://gw\"",
            "url = \"http://gw\"\nkind = \"passthrough\"",
        )
        .replace("${KEY_FILE}", "/k");
    let problems = problems(&text);
    assert!(
        problems.iter().any(|p| p
            == "backends.gw: kind = \"passthrough\" relays the request unmodified; a header_command is not run"),
        "{problems:#?}"
    );
}

#[test]
fn header_command_env_values_are_redacted_in_the_view() {
    let c = Config::parse(HEADER_COMMAND, |name: &str| {
        (name == "KEY_FILE").then(|| "/k".to_owned())
    })
    .unwrap();
    let view = view::masked(&c);
    let command = &view["backends"]["gw"]["header_command"];
    assert_eq!(command["command"], "sign --key=${KEY}");
    assert_eq!(command["timeout"], "5s");
    assert_eq!(command["env"]["GW_KEY_FILE"], view::REDACTED);
}

/// `text` loaded from a file with `presets` beside it, each `(name, text)`.
fn load(text: &str, presets: &[(&str, &str)]) -> Result<Config, ConfigError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, text).unwrap();
    if !presets.is_empty() {
        std::fs::create_dir(presets_dir(&path)).unwrap();
    }
    for (name, preset) in presets {
        std::fs::write(presets_dir(&path).join(name), preset).unwrap();
    }
    Config::load(&path)
}

fn load_problems(text: &str, presets: &[(&str, &str)]) -> Vec<String> {
    match load(text, presets) {
        Err(ConfigError::Invalid(p)) => p,
        other => panic!("expected validation failure, got {other:?}"),
    }
}

const OPENAI: &str = r#"
[server]
token = "secret"

[backends.local]
kind = "openai"
url = "http://127.0.0.1:1234"

[[models]]
id = "gemma"
backend = "local"
"#;

const CLIENT_PRESET: &str =
    "[variables]\nversion = \"1\"\n[headers]\nuser-agent = \"c/{version}\"\n";

/// `OPENAI` with `line` in the backend's table.
fn openai_backend(line: &str) -> String {
    OPENAI.replace("kind = \"openai\"", &format!("kind = \"openai\"\n{line}"))
}

#[test]
fn emulate_is_a_preset_name_or_a_table_with_variable_values() {
    let presets = [("client.toml", CLIENT_PRESET)];
    let c = load(&openai_backend("emulate = \"client\""), &presets).unwrap();
    assert_eq!(
        c.backends["local"].emulate,
        Some(EmulateConfig {
            preset: "client".into(),
            values: Default::default(),
        })
    );
    let text = format!("{OPENAI}emulate = {{ preset = \"client\", version = \"2\" }}\n");
    let c = load(&text, &presets).unwrap();
    assert_eq!(c.backends["local"].emulate, None);
    assert_eq!(
        c.models[0].emulate,
        Some(EmulateConfig {
            preset: "client".into(),
            values: [("version".to_owned(), "2".to_owned())].into(),
        })
    );
    for wrong in [
        "emulate = { version = \"2\" }",
        "emulate = { preset = \"client\", version = 2 }",
        "emulate = 3",
    ] {
        assert!(
            matches!(
                load(&openai_backend(wrong), &presets),
                Err(ConfigError::Parse(_))
            ),
            "{wrong}"
        );
    }
}

#[test]
fn emulate_applies_only_to_an_openai_backend() {
    let presets = [("client.toml", CLIENT_PRESET)];
    let text = format!("{MINIMAL}emulate = \"client\"\n").replace(
        "url = \"http://127.0.0.1:1234\"",
        "url = \"http://127.0.0.1:1234\"\nemulate = \"client\"",
    );
    assert_eq!(
        load_problems(&text, &presets),
        [
            "backends.local.emulate: applies only to kind = \"openai\"",
            "models[0].emulate: applies only to a backend with kind = \"openai\"",
        ]
    );
}

#[test]
fn emulate_must_name_a_preset_and_only_its_variables() {
    let presets = [
        ("client.toml", CLIENT_PRESET),
        ("other.toml", ""),
        ("notes.txt", "not a preset"),
    ];
    let text = format!(
        "{}emulate = {{ preset = \"client\", os = \"linux\", version = \"a\\nb\" }}\n",
        openai_backend("emulate = \"nope\"")
    );
    assert_eq!(
        load_problems(&text, &presets),
        [
            "backends.local.emulate: `nope` is not a preset; there are: `client`, `opencode`, `other`",
            "models[0].emulate.os: preset `client` declares no variable `os`",
            "models[0].emulate.version: the value cannot be sent in a header",
        ]
    );
    assert_eq!(
        problems(&openai_backend("emulate = \"client\"")),
        ["backends.local.emulate: `client` is not a preset; there are: `opencode`"],
        "text parsed without a file has the built-in presets only"
    );
}

#[test]
fn the_built_in_preset_needs_no_file_and_gives_its_name_to_none() {
    let c = Config::parse(&openai_backend("emulate = \"opencode\""), |_| None).unwrap();
    assert_eq!(
        c.backends["local"].emulate.as_ref().unwrap().preset,
        "opencode"
    );
    let text = openai_backend("emulate = { preset = \"opencode\", version = \"1.20.0\" }");
    assert!(load(&text, &[("other.toml", "")]).is_ok());

    assert_eq!(
        load_problems(
            &openai_backend("emulate = \"opencode\""),
            &[("opencode.toml", CLIENT_PRESET)]
        ),
        ["presets/opencode.toml: `opencode` is a built-in preset; give the file another name"],
        "whether a backend names it or not, and without a second problem at `emulate`"
    );
    assert_eq!(
        load_problems(OPENAI, &[("opencode.toml", "")]),
        ["presets/opencode.toml: `opencode` is a built-in preset; give the file another name"]
    );
}

#[test]
fn every_problem_of_a_preset_file_is_reported_under_its_file_name() {
    let presets = [
        (
            "client.toml",
            "tool_choice = \"auto\"\n[headers]\nuser-agent = \"c/{versoin}\"\n\"x y\" = \"1\"\n",
        ),
        ("fine.toml", CLIENT_PRESET),
        ("torn.toml", "[headers\n"),
    ];
    let found = load_problems(&openai_backend("emulate = \"client\""), &presets);
    assert_eq!(
        found[..3],
        [
            "presets/client.toml: headers: `x y` is not a valid header name",
            "presets/client.toml: headers: `user-agent`: `{versoin}` names no variable in [variables]",
            "presets/client.toml: `tool_choice` is not a preset key",
        ],
        "the backend that names the broken preset adds no problem of its own"
    );
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(
        found[3].starts_with("presets/torn.toml: line 1: "),
        "a preset nothing names is checked too: {found:?}"
    );
}

#[test]
fn a_configuration_without_a_presets_directory_loads() {
    let c = load(MINIMAL, &[]).unwrap();
    assert!(c.presets.problems().is_empty());
}

#[test]
fn the_view_shows_the_preset_and_the_value_of_each_variable() {
    let presets = [
        (
            "client.toml",
            "mid_conversation_system = \"merge\"\n[variables]\nversion = \"1\"\nos = \"linux\"\n[headers]\nuser-agent = \"c/{version}\"\n",
        ),
        ("plain.toml", ""),
    ];
    let text = format!(
        "{}emulate = {{ preset = \"client\", version = \"2\" }}\n\n[[models]]\nid = \"second\"\nbackend = \"local\"\n",
        openai_backend("emulate = \"plain\"")
    );
    let view = view::masked(&load(&text, &presets).unwrap());
    let backend = &view["backends"]["local"];
    assert_eq!(
        backend["emulate"],
        serde_json::json!({"preset": "plain", "variables": {}})
    );
    assert_eq!(
        backend["mid_conversation_system"],
        serde_json::Value::Null,
        "left out beside `emulate`, the preset decides"
    );
    assert_eq!(backend["headers"], serde_json::json!({}));
    assert_eq!(
        view["models"][0]["emulate"],
        serde_json::json!({"preset": "client", "variables": {"os": "linux", "version": "2"}})
    );
    assert_eq!(view["models"][1]["emulate"], serde_json::Value::Null);

    let view = view::masked(
        &load(
            &openai_backend("emulate = \"plain\"\nmid_conversation_system = \"user\""),
            &presets,
        )
        .unwrap(),
    );
    assert_eq!(view["backends"]["local"]["mid_conversation_system"], "user");
}

#[test]
fn the_view_of_a_backend_that_emulates_nothing_is_what_it_was() {
    let view = view::masked(&Config::parse(OPENAI, |_| None).unwrap());
    let backend = &view["backends"]["local"];
    assert_eq!(backend["mid_conversation_system"], "keep");
    assert_eq!(backend["emulate"], serde_json::Value::Null);
    assert_eq!(view["models"][0]["emulate"], serde_json::Value::Null);
}

#[test]
fn intercept_is_off_unless_its_table_is_present() {
    assert!(parse(MINIMAL).unwrap().intercept.is_none());
    let c = parse(&format!("{MINIMAL}\n[intercept]\n")).unwrap();
    let intercept = c.intercept.unwrap();
    assert_eq!(intercept.listen, "127.0.0.1:8788".parse().unwrap());
    assert!(intercept.ca_dir.ends_with("anthroxy/intercept"));
    assert!(intercept.origins.is_empty());
}

#[test]
fn intercept_ca_dir_expands_the_home_directory() {
    let c = parse(&format!("{MINIMAL}\n[intercept]\nca_dir = \"~/ca\"\n")).unwrap();
    let home = dirs::home_dir().unwrap();
    assert_eq!(c.intercept.unwrap().ca_dir, home.join("ca"));
}

#[test]
fn intercept_allow_lists_ranges_and_loopback_is_always_permitted() {
    let c = parse(&format!(
        "{MINIMAL}\n[intercept]\nallow = [\"192.168.1.0/24\", \"fd00::/8\"]\n"
    ))
    .unwrap();
    let intercept = c.intercept.unwrap();
    let permits = |peer: &str| intercept.permits(peer.parse().unwrap());
    assert!(permits("192.168.1.20"));
    assert!(permits("fd00::9"));
    assert!(permits("127.0.0.1") && permits("::1") && permits("::ffff:127.0.0.1"));
    assert!(!permits("192.168.2.20"));
    assert!(!permits("10.0.0.1"));

    let open = parse(&format!("{MINIMAL}\n[intercept]\n"))
        .unwrap()
        .intercept
        .unwrap();
    assert!(
        open.permits("203.0.113.9".parse().unwrap()),
        "no list serves everyone"
    );
}

#[test]
fn an_intercept_allow_entry_that_is_not_a_range_is_an_error() {
    let error = parse(&format!(
        "{MINIMAL}\n[intercept]\nallow = [\"10.0.0.0/40\"]\n"
    ))
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("10.0.0.0/40") && error.contains("allow"),
        "{error}"
    );
}

#[test]
fn intercept_listen_may_be_any_address() {
    for listen in ["0.0.0.0:8788", "192.168.1.21:8788", "[::1]:8788"] {
        let c = parse(&format!("{MINIMAL}\n[intercept]\nlisten = \"{listen}\"\n")).unwrap();
        assert_eq!(c.intercept.unwrap().listen, listen.parse().unwrap());
    }
}

#[test]
fn intercept_origins_name_an_intercepted_host_and_an_origin() {
    let p = problems(&format!(
        "{MINIMAL}\n[intercept.origins]\n\"example.com\" = \"http://127.0.0.1:1\"\n\"claude.ai\" = \"ftp://x\"\n"
    ));
    assert!(
        p.iter().any(|p| p.contains("intercept.origins.example.com")
            && p.contains("api.anthropic.com, claude.ai")),
        "{p:?}"
    );
    assert!(
        p.iter()
            .any(|p| p.starts_with("intercept.origins.claude.ai:") && p.contains("http")),
        "{p:?}"
    );
    let c = parse(&format!(
        "{MINIMAL}\n[intercept.origins]\n\"api.anthropic.com\" = \"http://127.0.0.1:9/\"\n"
    ))
    .unwrap();
    assert_eq!(
        c.intercept.unwrap().origins["api.anthropic.com"],
        "http://127.0.0.1:9"
    );
}

#[test]
fn a_model_may_declare_its_context_window() {
    let c = parse(&format!("{MINIMAL}context_window = 262144\n")).unwrap();
    assert_eq!(c.models[0].context_window, Some(262144));
    assert_eq!(parse(MINIMAL).unwrap().models[0].context_window, None);
}

#[test]
fn a_model_may_declare_that_it_takes_no_images() {
    let c = parse(&format!("{MINIMAL}images = false\n")).unwrap();
    assert_eq!(c.models[0].images, Some(false));
    assert_eq!(view::masked(&c)["models"][0]["images"], false);
    let c = parse(MINIMAL).unwrap();
    assert_eq!(c.models[0].images, None);
    assert_eq!(
        view::masked(&c)["models"][0]["images"],
        serde_json::Value::Null
    );
}

#[test]
fn a_model_may_name_tools_it_is_not_offered() {
    let c = parse(&format!(
        "{MINIMAL}drop_tools = [\"mcp__browser__*\", \"Workflow\", \"*\"]\n"
    ))
    .unwrap();
    assert_eq!(c.models[0].drop_tools, ["mcp__browser__*", "Workflow", "*"]);
    assert_eq!(
        view::masked(&c)["models"][0]["drop_tools"],
        serde_json::json!(["mcp__browser__*", "Workflow", "*"])
    );
    let c = parse(MINIMAL).unwrap();
    assert!(c.models[0].drop_tools.is_empty());
    assert_eq!(
        view::masked(&c)["models"][0]["drop_tools"],
        serde_json::json!([])
    );
}

#[test]
fn a_drop_tools_entry_is_a_name_or_a_prefix_ending_in_a_star() {
    assert_eq!(
        problems(&format!(
            "{MINIMAL}drop_tools = [\"Read\", \"\", \" \", \"mcp__*__click\", \"*Edit\", \"a**\"]\n"
        )),
        [
            "models[0].drop_tools: an entry must not be empty",
            "models[0].drop_tools: an entry must not be empty",
            "models[0].drop_tools: `mcp__*__click`: `*` can only be the last character",
            "models[0].drop_tools: `*Edit`: `*` can only be the last character",
            "models[0].drop_tools: `a**`: `*` can only be the last character",
        ]
    );
}

#[test]
fn drop_tools_cannot_be_declared_for_a_passthrough_backend() {
    let text = MINIMAL
        .replace(
            "token = \"secret\"",
            "token = \"secret\"\nlisten = \"127.0.0.1:8787\"\nv1_auth = \"none\"",
        )
        .replace(
            "url = \"http://127.0.0.1:1234\"",
            "url = \"http://127.0.0.1:1234\"\nkind = \"passthrough\"",
        );
    assert_eq!(
        problems(&format!("{text}drop_tools = [\"Workflow\"]\n")),
        [
            "models[0].backend: `local` has kind = \"passthrough\"; its models come from the backend, not [[models]]"
        ]
    );
}

#[test]
fn a_zero_context_window_is_refused_with_the_models_index() {
    let p = problems(&format!(
        "{MINIMAL}\n[[models]]\nid = \"other\"\nbackend = \"local\"\ncontext_window = 0\n"
    ));
    assert_eq!(
        p,
        ["models[1].context_window must be positive; leave it out when the window is not known"]
    );
}

#[test]
fn the_masked_view_shows_a_models_context_window() {
    let text = format!(
        "{MINIMAL}context_window = 32768\n\n[[models]]\nid = \"other\"\nbackend = \"local\"\n"
    );
    let view = view::masked(&parse(&text).unwrap());
    assert_eq!(view["models"][0]["context_window"], 32768);
    assert_eq!(view["models"][1]["context_window"], serde_json::Value::Null);
}
