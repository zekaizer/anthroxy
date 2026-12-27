//! The commented configuration written by `anthroxy init`. Valid as-is.

pub const EXAMPLE: &str = r##"# anthroxy configuration
#
# One endpoint for Claude Code in front of several Anthropic-compatible
# backends. Point Claude Code at this router (see `anthroxy env`) and pick
# any model below with /model — switching takes effect on the next request.
#
# `${NAME}` is replaced with the environment variable NAME when the file is
# loaded. Write `$${NAME}` to keep a literal `${NAME}` for a shell command. A
# credential `command` is the exception: its `${NAME}` is resolved each time
# it runs, so the secret never sits in the loaded configuration. It does reach
# the `sh -c` argument, visible in `ps`: read a secret as `$NAME` there instead.

[server]
# Listen on every interface so Claude Code on the Windows host can reach a
# router running inside WSL2. Use "127.0.0.1:8787" to stay local.
listen = "0.0.0.0:8787"
# The one token Claude Code presents (as ANTHROPIC_AUTH_TOKEN). Generated at
# init; replace it with anything you like, or keep it out of this file with
# token = { kind = "env", name = "ANTHROXY_TOKEN" }.
token = "__TOKEN__"
# How /v1 authenticates. "token" (default) requires this value as x-api-key
# or Authorization: Bearer. "none" is unauthenticated /v1 and requires a
# loopback listen; the console still uses token. A kind = "passthrough"
# backend requires "none": it forwards the client's own credential, which
# under "token" would be this router token.
# v1_auth = "token"
# Largest accepted request body. Claude Code sends whole conversations.
max_body_bytes = "64MiB"

[logging]
# Log filter: error | warn | info | debug | trace, or a tracing directive such
# as "anthroxy=debug,info". `--log-level` and RUST_LOG override this.
level = "info"
# "text" for humans, "json" for log shippers.
format = "text"
# Uncomment to write every request/response body plus routing metadata to
# disk, one directory per request. Handy when a backend misbehaves.
# body_dir = "~/.local/state/anthroxy/bodies"
# Recorded exchanges older than this are deleted (checked every 10 minutes).
# "0s" keeps everything.
body_retention = "7d"

[stats]
# One line per /v1/messages exchange (routing, status, timings, token usage;
# never message content), summarised on the console at http://<router>/.
# enabled = true
# Default: $XDG_STATE_HOME/anthroxy/stats (~/.local/state/anthroxy/stats).
# dir = "~/.local/state/anthroxy/stats"
# Files for days older than this are deleted; "0s" keeps everything.
retention = "90d"

[upstream]
# Connection establishment limit per attempt.
connect_timeout = "10s"
# Non-stream: the whole response after connect. Longer than a stream's first
# byte because the backend holds the body until generation finishes.
non_stream_timeout = "15m"
# Stream: silence until the model's first output (queue + prefill). A message
# opening or a keep-alive is not output; each one restarts the wait.
stream_first_byte_timeout = "5m"
# Stream: silence after the first output; resets on each chunk.
stream_idle_timeout = "60s"
# Extra attempts after a connection failure (never after a timeout, never once
# the response has started).
retries = 2
# Doubled on each further attempt, up to 30s.
retry_backoff = "200ms"
# Upstream status codes retried like a connection failure, e.g. [502, 503].
retry_on_status = []
# HTTPS backends are verified against the built-in Mozilla roots plus the OS
# certificate store (or SSL_CERT_FILE when set). Uncomment to trust a private
# CA from a PEM file as well, e.g. behind a corporate TLS proxy.
# ca_certificate = "~/.config/anthroxy/corp-root.pem"

# ---------------------------------------------------------------------------
# Backends: one table per server. `url` is the origin; the request path
# (/v1/messages) is appended unchanged. `kind` is "anthropic" (default) for
# a server that speaks the Messages API, "openai" for one that speaks Chat
# Completions.
# ---------------------------------------------------------------------------

[backends.local]
url = "http://127.0.0.1:1234"
# credential kinds:
#   { kind = "none" }                                   (default)
#   { kind = "static",  value = "sk-...", header = "x_api_key" }
#   { kind = "env",     name = "VLLM_API_KEY" }     (the service reads `env`
#                                                    beside this file)
#   { kind = "command", command = "cat ~/.token", refresh = "5m", timeout = "10s" }
# `header` is "bearer" (Authorization: Bearer ...), "x_api_key", or any header
# as { name = "api-key" } / { name = "authorization", scheme = "Token" }.
# A command may print `{"token": "...", "expires_at": ...}` instead, with
# output = "json"; it is then also re-run two minutes before `expires_at`.
credential = { kind = "none" }

# [backends.vllm]
# url = "http://10.0.0.5:8000"
# credential = { kind = "env", name = "VLLM_API_KEY" }
# # Request body fields this backend rejects as unknown, removed before
# # forwarding. Dot-separated paths reach into objects (not arrays).
# drop_fields = ["context_management", "metadata.user_id"]
# # Fields set in the body this backend receives, by the same paths, after
# # the drop. A string may read the client's request with `{header:<name>}`,
# # as in `headers`; a field with nothing to read is left out.
# set_fields = { "chat_template_kwargs.enable_thinking" = false, "extraData.sessionId" = "cc-{header:x-claude-code-session-id}" }
# # Client headers this backend never sees, for a gateway that refuses what it
# # does not know. A name, a `*` pattern, or `@claude-code` for the headers
# # Claude Code adds to name itself and its SDK (x-stainless-*, x-app,
# # anthropic-dangerous-direct-browser-access, x-claude-code-session-id).
# # user-agent is not among them; name it to drop it too.
# drop_headers = ["@claude-code", "x-app-version"]

# A server that speaks the OpenAI Chat Completions API. Requests are
# translated to /v1/chat/completions and answers back to Messages events;
# `count_tokens` is answered 404 by the router. `anthropic_beta` does not
# apply here.
# [backends.inhouse]
# kind = "openai"
# url = "https://llm.example.corp"
# credential = { kind = "env", name = "INHOUSE_API_KEY" }
# # Where `anthroxy check` and the console read this backend's model list;
# # defaults to /v1/models. The chat path is not configurable.
# models_path = "/llm/api/models"
# # A system message that is not the first message is sent where it is
# # ("keep"), folded into the leading one ("merge") or sent as a user message
# # ("user"), for a chat template that refuses it anywhere else (Qwen 3.5+).
# mid_conversation_system = "merge"
# # Requests written the way another client of this server writes them: its
# # headers and their order, its body fields, the shape of its messages.
# # "opencode" is built in; presets/<name>.toml beside this file adds more.
# emulate = "opencode"

# Grok via xAI Chat Completions. Login once with `scripts/xai-oauth login`,
# then the command credential re-runs `print` before expiry. `live_models`
# pulls identity from GET /v1/models (OpenAI or Anthropic list); [[models]]
# still win on id. Passthrough uses the same decoder.
# [backends.grok]
# kind = "openai"
# url = "https://api.x.ai"
# live_models = true
# credential = { kind = "command", command = "/path/to/anthroxy/scripts/xai-oauth print", output = "json", refresh = "5m" }
# [[models]]
# id = "grok"
# backend = "grok"
# upstream_model = "grok-4"
# display_name = "Grok"

# A backend whose token another program keeps fresh; the command is re-run
# every `refresh`, and once more immediately if the backend answers 401.
# [backends.claude]
# url = "https://api.anthropic.com"
# credential = { kind = "command", command = "cat ~/.claude-oauth-token", refresh = "5m" }
# # A backend that answers only through a proxy names it; http_proxy and
# # friends in the environment are ignored. Userinfo is sent as basic auth.
# proxy = "http://proxy.corp:3128"
# # Beta flags merged into the client's anthropic-beta header.
# anthropic_beta = ["oauth-2025-04-20"]
# # Headers forced on every request to this backend. `{header:<name>}` is
# # replaced with what the client sent under that header, so a value can
# # travel under the name a gateway reads; when the client sent none, the
# # forced header is left out.
# [backends.claude.headers]
# "anthropic-version" = "2023-06-01"
# "x-session-id" = "cc-{header:x-claude-code-session-id}"

# A gateway that wants each request signed (an issue time, a nonce, a body
# hash). The command runs for every attempt and prints a JSON object of
# headers; it is told the attempt through ANTHROXY_BACKEND, ANTHROXY_METHOD,
# ANTHROXY_URL, ANTHROXY_PATH, ANTHROXY_MODEL, ANTHROXY_REQUEST_ID,
# ANTHROXY_ATTEMPT and ANTHROXY_BODY_SHA256, plus `env` below. A failed run
# answers 502 and nothing is sent.
# [backends.signed.header_command]
# command = "python3 ~/.config/anthroxy/sign.py"
# timeout = "5s"
# [backends.signed.header_command.env]
# SIGN_KEY_FILE = "/home/me/.config/anthroxy/gateway.key"
# SIGN_SESSION = "{header:x-claude-code-session-id}"

# ---------------------------------------------------------------------------
# Models: what Claude Code sees, in picker order.
#   id             name shown to and sent by Claude Code
#   backend        which [backends.*] serves it
#   upstream_model what that backend calls it (defaults to id)
#   display_name   label in the /model picker (defaults to id)
#   aliases        extra ids routed here, e.g. Claude Code's built-in model
#                  names so its background requests land on your backend
#   context_window tokens of context the model accepts (optional); Claude
#                  Code is told a window from 100000 tokens up
#   images         false for a model that takes no images (optional); Claude
#                  Code is then told to leave them out
#   drop_tools     tools the model is not offered (optional): names, or
#                  prefixes ending in `*`; for a model that is slow to read
#                  Claude Code's tool definitions, or has no room for them
# ---------------------------------------------------------------------------

[[models]]
id = "local-default"
backend = "local"
upstream_model = "gemma-4-e2b-it-qat"
display_name = "Local (LM Studio)"
aliases = ["claude-haiku-4-5", "claude-haiku-4-5-20251001"]
# context_window = 262144
# images = false
# drop_tools = ["mcp__Claude_Browser__*", "Workflow"]

# [[models]]
# id = "qwen"
# backend = "vllm"
# # Overrides the backend's mid_conversation_system for this model (openai kind).
# # mid_conversation_system = "merge"
# upstream_model = "Qwen/Qwen3.5-32B"

[routing]
# Where requests for an unlisted model go. Remove to reject them with 404.
default_model = "local-default"

# Claude Code's HTTPS proxy, for sessions that cannot take ANTHROPIC_BASE_URL
# (the desktop app's SSH sessions): the subscription stays with Anthropic and
# [[models]] are routed. Needs `anthroxy intercept init`; see docs/intercept.md.
# [intercept]
# listen = "127.0.0.1:8788"
"##;

/// The example with a freshly generated token in place.
pub fn render(token: &str) -> String {
    EXAMPLE.replace("__TOKEN__", token)
}

/// 32 URL-safe random characters.
pub fn generate_token() -> String {
    use rand::RngExt;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    (0..32)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn example_is_a_valid_configuration() {
        let text = render("test-token");
        let config = Config::parse(&text, |_| None).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(config.server.token.resolve().unwrap(), "test-token");
        assert_eq!(config.models.len(), 1);
        assert_eq!(
            config.routing.default_model.as_deref(),
            Some("local-default")
        );
    }

    #[test]
    fn the_commented_openai_backend_is_valid_once_uncommented() {
        let (_, rest) = EXAMPLE.split_once("# [backends.inhouse]\n").unwrap();
        let (block, _) = rest.split_once("\n\n").unwrap();
        let block: Vec<&str> = block
            .lines()
            .map(|line| line.strip_prefix("# ").unwrap())
            .collect();
        let text = format!(
            "{}\n[backends.inhouse]\n{}\n",
            render("test-token"),
            block.join("\n")
        );
        let config = Config::parse(&text, |_| None).unwrap_or_else(|e| panic!("{e}"));
        let emulate = config.backends["inhouse"].emulate.as_ref();
        assert_eq!(emulate.map(|key| key.preset.as_str()), Some("opencode"));
    }

    #[test]
    fn the_commented_context_window_is_one_claude_code_follows_once_uncommented() {
        let text = render("test-token").replace("# context_window = ", "context_window = ");
        let config = Config::parse(&text, |_| None).unwrap_or_else(|e| panic!("{e}"));
        let window = config.models[0].context_window;
        assert!(
            window.is_some_and(|w| w >= 100_000),
            "Claude Code ignores a smaller window: {window:?}"
        );
    }

    #[test]
    fn the_commented_drop_tools_is_valid_once_uncommented() {
        let text = render("test-token").replace("# drop_tools = ", "drop_tools = ");
        let config = Config::parse(&text, |_| None).unwrap_or_else(|e| panic!("{e}"));
        assert!(!config.models[0].drop_tools.is_empty());
    }

    #[test]
    fn the_commented_intercept_table_is_valid_once_uncommented() {
        let (_, block) = EXAMPLE.split_once("# [intercept]\n").unwrap();
        let block: Vec<&str> = block
            .lines()
            .map(|line| line.strip_prefix("# ").unwrap())
            .collect();
        let text = format!(
            "{}\n[intercept]\n{}\n",
            render("test-token"),
            block.join("\n")
        );
        let config = Config::parse(&text, |_| None).unwrap_or_else(|e| panic!("{e}"));
        assert!(config.intercept.unwrap().listen.ip().is_loopback());
    }

    #[test]
    fn generated_tokens_are_long_and_distinct() {
        let a = generate_token();
        let b = generate_token();
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }
}
