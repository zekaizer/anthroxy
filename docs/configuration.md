# Configuration

Every key anthroxy reads, and what each one does. The README covers the few
lines needed to start; this page is the reference. `anthroxy init --stdout`
prints a fully commented example, and `anthroxy check` reports every problem in
the file at once with its TOML path.

The file lives at `~/.config/anthroxy/config.toml`, overridden by `--config` or
`ANTHROXY_CONFIG`.
## The file

```toml
[server]
listen = "0.0.0.0:8787"          # 0.0.0.0 so the Windows host reaches a WSL2 router
token = "…"                      # what Claude Code sends as ANTHROPIC_AUTH_TOKEN

[logging]
level = "info"                   # error|warn|info|debug|trace or a tracing directive
format = "text"                  # or "json"
# body_dir = "/var/tmp/anthroxy"   # record every request/response (see [Operating](operating.md))
body_retention = "7d"            # delete recorded exchanges older than this; "0s" keeps all

[stats]
# enabled = false                # on by default: one line per /v1/messages exchange
# dir = "~/.local/state/anthroxy/stats"   # default: $XDG_STATE_HOME/anthroxy/stats
retention = "90d"                # delete daily files older than this; "0s" keeps all

[upstream]
connect_timeout = "10s"
non_stream_timeout = "15m"       # whole non-stream response after connect
stream_first_byte_timeout = "5m" # stream: silence until the model's first output (see the reference below)
stream_idle_timeout = "60s"      # stream: silence after that
retries = 2                      # after connection failures only
retry_backoff = "200ms"
retry_on_status = []             # e.g. [502, 503]
# ca_certificate = "~/.config/anthroxy/corp-root.pem"   # extra trust anchor (see the reference below)

[backends.vllm]
url = "http://10.0.0.5:8000"
credential = { kind = "env", name = "VLLM_API_KEY", header = "bearer" }
drop_fields = ["context_management"]        # body fields this backend rejects as unknown

[backends.claude]
url = "https://api.anthropic.com"
credential = { kind = "command", command = "cat ~/.claude-token", refresh = "5m" }
anthropic_beta = ["oauth-2025-04-20"]        # merged into the client's anthropic-beta

[backends.cli]                               # a CLI that reports its token's expiry
url = "https://gateway.example.com"
credential = { kind = "command", command = "some-cli token --json | jq '{token: .access_token, expires_at: .expires_at}'", output = "json" }
# proxy = "http://proxy.corp:3128"          # reached only through this proxy (see the reference below)

[backends.inhouse]                           # a server that speaks OpenAI Chat Completions
kind = "openai"
url = "https://llm.example.corp"
credential = { kind = "env", name = "INHOUSE_API_KEY" }
# set_fields = { "chat_template_kwargs.enable_thinking" = false }   # body fields this backend is given
# emulate = "opencode"                       # write requests the way that client does (openai kind only)

[backends.grok]                              # xAI Chat Completions + OAuth helper
kind = "openai"
url = "https://api.x.ai"
live_models = true                           # identity from GET /v1/models
credential = { kind = "command", command = "/path/to/anthroxy/scripts/xai-oauth print", output = "json", refresh = "5m" }

[[models]]
id = "qwen"                      # what Claude Code sees and sends
backend = "vllm"
upstream_model = "Qwen/Qwen3.5-32B"          # what vLLM calls it (default: id)
display_name = "Qwen 3.5 32B"                # /model picker label (default: id)
aliases = ["claude-haiku-4-5", "claude-haiku-4-5-20251001"]
context_window = 262144                      # tokens of context it accepts (optional)
images = false                               # it takes no images (default: true)
drop_tools = ["mcp__Claude_Browser__*", "Workflow"]   # tools it is not offered (optional)
# mid_conversation_system = "merge"           # overrides the backend's (openai kind only)

[[models]]
id = "sonnet"
backend = "claude"
upstream_model = "claude-sonnet-5"

[routing]
default_model = "qwen"           # unknown model ids go here; omit to reject them with 404

[intercept]                      # optional: Claude Code's HTTPS proxy (see the reference below)
listen = "127.0.0.1:8788"        # the default; a LAN address lets other machines in
# allow = ["192.168.1.0/24"]     # with a LAN address: the peers served besides loopback
# ca_dir = "~/.config/anthroxy/intercept"
# origins = { "api.anthropic.com" = "http://127.0.0.1:9000" }   # tests and mirrors
```

## Reference

### Values and files

- `${NAME}` in any string value is replaced with the environment variable `NAME`
  at load time; `$${NAME}` keeps a literal `${NAME}` for shell commands. A
  credential `command` and a `header_command.command` are the exception: they
  keep their `${NAME}` references and
  resolves them each time it runs, so a secret it names never sits in the
  loaded configuration, the console or `check` output (that every variable
  exists is still checked at load). The substituted value is part of the
  `sh -c` argument, where any local account can see it in `ps`; a secret belongs
  in `$NAME`, which the shell resolves, or in the script the command runs.
- The service reads variables from `env` beside the configuration file
  (`~/.config/anthroxy/env`): `NAME=value` lines, no `export`, mode 600. `check`
  warns when other accounts can read it. A shell does not read it, so
  `set -a; . ~/.config/anthroxy/env; set +a` before a command that needs one. A
  unit installed before this file existed needs `anthroxy service install`
  again.
- `server.token` is the value itself or `{ kind = "env", name = "VAR" }`. The
  variable is read when the router starts or reloads and by `anthroxy env`, with
  surrounding whitespace dropped; `check` reports one that is unset or empty and
  carries on, and the commands that do not use the token run without it. A new
  value takes a restart. `token = "${VAR}"` also works, but it is resolved at
  load, so without the variable no command that reads the file runs.
- Unknown keys are errors. `check` reports every problem at once with its TOML
  path.

### Backends

- A backend `url` is an origin, optionally with a path prefix
  (`http://host/openai`); the request path is appended to it, so it must carry
  no query string or fragment.
- `drop_fields` removes request body fields before forwarding to that backend,
  for servers that reject parameters they do not know (vLLM and
  `context_management`, for example). Paths are dot-separated object keys
  (`metadata.user_id`); arrays cannot be reached and `model` cannot be dropped.
  The `anthropic-beta` header is left alone. Claude Code's own
  `CLAUDE_CODE_DISABLE_EXPERIMENTAL_BETAS=1` is the client-side alternative, but
  it applies to every backend in the session.
- `set_fields` sets fields in the request body that backend receives, by the
  same dot-separated paths as `drop_fields`. Objects on the way are created,
  and a step that is not an object is replaced by one. A table is the paths of
  its entries: `metadata.user_id = "u"`, `metadata = { user_id = "u" }` and
  `"metadata.user_id" = "u"` are one spelling, and each sets that one field
  beside whatever else `metadata` holds. A value is anything else JSON can
  hold: a string, number, boolean or array (a date is sent as its text; an
  empty table is an empty object, and a table inside an array is an object set
  whole). A string in it, at any depth, may contain `{header:<name>}` exactly
  as in `headers` below; a field whose value names a header the client did not
  send is left out whole, and the other fields are still set. It applies after
  `drop_fields` and replaces what the client sent at that path. On a `kind = "openai"` backend the paths name fields of the
  Chat Completions body, since that is the body the backend receives, while
  `drop_fields` there still names fields of the Messages body. `model` and
  `stream` cannot be set, because the router reads them, and no path may be
  named twice or lie inside another. The values are not secrets: the console
  shows them and the body log holds them as sent, so a credential belongs in
  `credential` or `headers`. For a gateway that wants each request to say
  which session it belongs to:

  ```toml
  [backends.gateway.set_fields]
  "extraData.clientVersion" = "1.0.0"
  "extraData.sessionId" = "cc-{header:x-claude-code-session-id}"
  ```

  See ADR-0019.
- `headers` sets headers on every request to that backend, replacing whatever
  the client sent under the same name. A value may contain `{header:<name>}`,
  which is replaced per request with the value the client sent under that
  header (its first value, when the client repeated it), read before
  `drop_headers` applies; text around it is kept, so
  `"x-session-id" = "cc-{header:x-claude-code-session-id}"` hands a gateway the
  session under the name and shape it reads. When the client sent no such
  header, or sent it empty or as bytes that are not UTF-8, the forced header is
  left out, and the client's own value under its name is not sent either. For
  that reason `content-type`, which no request can do without, takes no
  placeholder. `authorization`, `x-api-key` and `proxy-authorization` cannot
  be named: they carry the client's credential. A
  request the router makes on its own (the probe of `check` and the console)
  has no client behind it, so a value with a placeholder is absent from it; the
  console's test request names a session of its own, so
  `x-claude-code-session-id` can be read there. A header may be named once:
  two keys that differ only in case are an error. Forced values are shown as
  `<redacted>` wherever headers are reported. See ADR-0019.
- `header_command` computes headers for every attempt, for a gateway that
  wants a value no file can hold, such as a token with an issue time and a
  nonce, encrypted or signed:

  ```toml
  [backends.gw.header_command]
  command = "python3 ~/.config/anthroxy/sign.py"  # through sh -c
  timeout = "5s"                                  # default; 0 is refused
  [backends.gw.header_command.env]
  SIGN_KEY_FILE = "/home/me/.config/anthroxy/gateway.key"
  SIGN_SESSION = "cc-{header:x-claude-code-session-id}"
  ```

  The command runs once per attempt, retries included, with nothing kept
  between runs: no cache, no previous value on a failure, no queue, so
  concurrent requests run it concurrently. It gets the router's environment
  plus `ANTHROXY_BACKEND`, `ANTHROXY_METHOD`, `ANTHROXY_URL` (the full URL
  sent to, without userinfo, which travels as basic auth), `ANTHROXY_PATH`, `ANTHROXY_MODEL` (the upstream model, empty when
  the request names none), `ANTHROXY_REQUEST_ID` (empty for a request the
  router makes itself), `ANTHROXY_ATTEMPT` (from 1) and `ANTHROXY_BODY_SHA256`
  (hex digest of the exact bytes sent), and then `env`. An `env` value expands
  `${NAME}` at load and `{header:<name>}` per request as in `headers`; a
  variable whose header the client did not send is not set. `env` names are
  shell variable names and may not begin `ANTHROXY_`. The command keeps its
  `${NAME}` for the shell, as a credential command does.

  It must exit 0 and print one JSON object of at least one member, each value
  a string: `{"x-gw-iat": "1763...", "x-gw-token": "..."}`. Each member is a
  header set on that attempt, replacing the client's value and `headers` under
  that name; the credential is set after it. The credential's header, framing
  and hop-by-hop headers, `host`, `content-type` and `x-anthroxy-*` are
  refused, so with `credential = { kind = "none" }` the command may set
  `authorization`. Anything else (another exit status, the `timeout`, more
  than 64 KiB on a stream, output of another shape) answers 502 and the
  attempt is not sent. The probe of `check`, the console's and a live model
  list run it too. The values are never logged, recorded or shown; the console
  lists each run's time, duration, outcome and header names, and the body
  log's request headers do not include them. A Python interpreter's start
  costs tens of milliseconds per attempt. `kind = "passthrough"` takes none.
  See ADR-0021.
- `live_models = true` fetches `GET {url}{models_path}` and publishes those ids
  as Anthropic model identity (`id`, `display_name`, `created_at`). Anthropic
  and OpenAI list JSON both work (ADR-0017). `kind = "passthrough"` always does
  this. Configured `[[models]]` still win on the same id. A backend with
  `live_models` may omit `[[models]]`. The list is cached for 30 seconds;
  concurrent misses share one fetch, which has its own 10 second deadline, so
  a backend that never answers cannot hold every request naming an unknown
  model.
- `kind = "openai"` marks a backend that speaks the OpenAI Chat Completions API.
  `POST /v1/messages` is translated and sent to `<url>/v1/chat/completions`:
  `system`, messages, tool definitions, tool calls and results, and base64
  images are mapped (an image inside a tool result rides in the following user
  message, since tool messages are text-only); `metadata.user_id` and
  `output_config.effort` become `user` and `reasoning_effort`; `cache_control`,
  `context_management`, `top_k` and the `thinking` parameter are dropped, as are
  `thinking` blocks in the history; a PDF or other `document` block is replaced
  by a note saying it was omitted, so the model can say so instead of the turn
  failing. The answer is translated back, streaming included;
  `reasoning_content` appears as thinking blocks (removed again before any
  Anthropic backend sees them, so switching models back costs no failed request;
  likewise, tool call ids with characters the Anthropic API rejects, such as
  vLLM's `functions.<name>:<n>` for Kimi models, are rewritten on the way to an
  Anthropic backend), and cached and reasoning token counts reach Claude Code
  when the server reports them. `count_tokens` is answered 404 by the router.
  `mid_conversation_system` says where a `system` message that is not the
  first message goes, for a chat template that refuses one anywhere else
  (Qwen 3.5 and later answer 400 `System message must be at the beginning`):
  `"keep"` (default) sends it where it is, `"merge"` appends its text to the
  leading system message, `"user"` sends it as a user message wrapped in
  `<system-reminder>`, the tag Claude Code itself uses for system notes inside
  a user turn; the key is
  refused on any other kind. A `[[models]]` entry may carry the same key to
  override its backend's value, for a gateway that serves such a model beside
  others. `anthropic_beta` is not accepted on such a backend, and
  `anthropic-version`/`anthropic-beta` are not sent to it. `check` still probes
  `GET /v1/models`, so a server without that endpoint fails `check` while
  `serve` works. See [Translation](translation.md) for the exact mapping.
- `emulate` names a client emulation preset for a `kind = "openai"` backend.
  The request is then written the way that client writes it: its headers,
  their order and case, the protocol, the body fields and their order, and the
  shape of the messages. `emulate = "opencode"` uses the built-in preset, and
  a table gives a preset variable another value
  (`emulate = { preset = "opencode", version = "1.20.0" }`). A `[[models]]`
  entry may carry the key to replace its backend's. A key written on the
  backend (`headers`, `drop_headers`, `set_fields`,
  `mid_conversation_system`) wins over the preset's. The key is refused on any
  other kind. See [Client emulation presets](emulation.md) for the preset file
  and every key in it.

### Models

- `context_window` declares how many tokens of context a `[[models]]` entry's
  model accepts. It is optional; zero is refused. Left out, the model has no
  declared window. `GET /v1/models` lists it, and the console's configuration
  view shows it per model. `anthroxy env`, and the console's environment view,
  set `CLAUDE_CODE_MAX_CONTEXT_TOKENS` to the largest declared window, the
  window Claude Code assumes for a model it does not recognise; with no
  declared window the variable is left out. Beside the variables they print a
  settings fragment, `{"modelSettings": {<name>: {"autoCompactWindow": N}}}`,
  with the id and every alias of each model whose window is at least 100000;
  Claude Code ignores a smaller one. Its context gauge and the point where it
  compacts follow that window once the fragment is in its settings. The JSON
  format holds it beside `env`; the shell and PowerShell formats print it as
  one comment line to copy into `~/.claude/settings.json`. `anthroxy claude`
  passes it as `--settings` before the arguments it was given. When those
  arguments carry their own `--settings`, it passes them unchanged and says
  that the windows were not passed. With `--intercept` both carry the fragment
  and neither variable (ADR-0029). While no model declares a window of at
  least 100000, `anthroxy env`, `anthroxy claude` and the console's
  environment view also set
  `CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT=1`, and every model
  compacts only after its backend refuses. Once one does, the variable is left
  out, so a session that has only the variables compacts by itself at the
  largest declared window. ADR-0024 records why the window is declared here.
- `images = false` declares that a model takes no images. Without it, one image
  in the conversation can stop the session: Claude Code sends the image again
  with every turn and with `/compact`, and the backend refuses each time. With
  it, the router refuses a `/v1/messages` request that holds an image, before
  the backend sees it, in words that make Claude Code leave the images out and
  send the request again. Claude Code 2.1.354 and later tells the user that the
  model cannot read images, and sends images the user attached to a model
  selected later. An earlier version removes them from the conversation for
  good. ADR-0026 records what each version does.
- `drop_tools` lists tools the model is not offered. An entry is a tool name, or
  a prefix ending in `*`: `mcp__Claude_Browser__*` is every tool of that MCP
  server, `mcp__*` every MCP tool, `*` every tool. Case counts, and a `*`
  anywhere else is refused. Use it for a local model that is slow to read a long
  prompt or has a small window: Claude Code sends its tool definitions with
  every request, and they can be half of it. The definitions are taken out of
  `/v1/messages` and `count_tokens` requests for that model only, wherever the
  request offers the tool; the calls and results already in the conversation
  stay, and so does a tool that `tool_choice` names. It is not a permission:
  Claude Code still has the tool and runs it if the model calls it anyway. Do
  not drop a tool that `ToolSearch` may load for a backend that resolves
  `tool_reference` blocks itself, as the Anthropic API does; that API refuses a
  reference to a tool the request does not define.

  To see which tools a request carries, set `logging.body_dir` and open the
  request in the console's Recordings tab: its Tools section lists them in one
  group for the built-in ones and one per MCP server, each with its size. A
  recording is the request as the backend received it, so a dropped tool is not
  there. The detail of a request in the Requests tab counts the tools as Claude
  Code sent them. ADR-0031 records the decision.

### Credentials

- Credential kinds: `none` (default), `static`, `env` (`name = "VAR"`),
  `command`. `header` is `bearer` (default, `Authorization: Bearer <token>`),
  `x_api_key` (`x-api-key: <token>`), or any header as `{ name = "api-key" }` /
  `{ name = "authorization", scheme = "Token" }`; a `scheme` is written before
  the token with one space.
- An `env` credential reads its variable when the router starts or reloads and
  drops surrounding whitespace; one that is unset, empty or not valid in a
  header fails `check`, `serve` and the reload. A running process keeps the
  environment it started with, so a new value takes a restart. A key that
  changes without one belongs in a `command` that reads a file.
- A `command` credential runs through `sh -c`. With `output = "text"` (default)
  trimmed stdout is the token; with `output = "json"` stdout is
  `{"token": "...", "expires_at": ...}`, where the optional `expires_at` is an
  RFC 3339 timestamp or a number of unix seconds (milliseconds when ≥ 10^11,
  fractions allowed, up to year 9999). The command is re-run after `refresh`,
  two minutes before `expires_at`, and once more immediately if the backend
  answers 401/403. A token whose `expires_at` has passed is an error, not sent
  upstream. When a refresh fails, a JSON token more than two minutes from its
  `expires_at` keeps being sent, with the command retried at most every 30
  seconds, so a brief token-helper outage does not fail requests; a text token
  is not reused past `refresh` (ADR-0015). A value the backend rejected is
  re-acquired once; when the command hands the same value back, further
  requests rejected with it wait 30 seconds before it is run again rather
  than each running it. The command runs in its own process
  group, killed whole when `timeout` passes, and may print at most 64 KiB on
  each of stdout and stderr; more is a failed run.

### Reaching a backend

- HTTPS backends are verified against the Mozilla roots built into the binary
  plus the OS certificate store (`update-ca-certificates` on Ubuntu, the
  keychain on macOS). `SSL_CERT_FILE` / `SSL_CERT_DIR` replace the OS store when
  set; under systemd they go in the `env` file.
  `upstream.ca_certificate` adds every certificate in a PEM file on top, for a
  private CA that should travel with the configuration file; a file that cannot
  be read or holds no certificate fails `check` and `serve`. There is no way to
  skip verification.
- Backends are reached at the URL the file names: `http_proxy` / `https_proxy` /
  `all_proxy` / `no_proxy` in the environment are ignored, so an ambient proxy
  cannot take a backend request, and the credential on it, somewhere the
  configuration never named. A backend that answers only through a proxy names
  it as `proxy = "http://proxy.corp:3128"` (`https://` as well;
  `http://user:${PROXY_PASSWORD}@proxy.corp:3128` sends basic auth, and the
  userinfo is redacted wherever the configuration is shown). The proxy belongs
  to the backend's origin, so backends sharing a scheme, host and port must name
  the same proxy or none. An `https` backend is tunnelled with `CONNECT` and
  still verified end to end; a TLS-intercepting proxy needs its CA (see the
  previous bullet). See ADR-0012.

- A backend URL may carry userinfo (`https://user:${GATEWAY_PASSWORD}@gw.corp`),
  which is sent as basic auth. It is a secret like any other: wherever the
  router shows a backend URL — the console, `check`, the startup lines, a
  rejected configuration — the userinfo is replaced by `<redacted>`.
- `upstream.stream_first_byte_timeout` and `upstream.stream_idle_timeout` bound
  how long a streaming backend may stay silent, before and after the model's
  first output. The first covers the wait for response headers, the queue and
  the prompt's processing. A backend may open its stream before all that is
  done: `message_start`, an empty content block, a role-only chunk, a ping or
  an SSE comment is not output, and each restarts the wait instead of ending
  it; that wait is `stream_idle_timeout` when it is the longer of the two. From
  the first text, thinking or tool call on, `stream_idle_timeout` applies and
  every chunk, keep-alives included, restarts it. It also applies from the first
  chunk to a stream that stops in the middle of an event, to events the router
  does not recognise and to an answer that is not `text/event-stream`. The log
  names whichever ran out (`upstream.stream_idle_timeout elapsed`).
- `upstream.retries` sends a request again only when the backend never saw it:
  a connection that was refused, or reset before the request was written (one
  closed after it, before any status line, is not resent: the backend may have
  acted on it), or a status listed in `retry_on_status`. The wait before a retry is `retry_backoff`, doubled on each
  further attempt and never longer than 30 seconds, so a generous retry count
  cannot put a request to sleep for hours. When the last attempt could not
  connect either, Claude Code is told not to send the request again (ADR-0030):
  raise `retries` for a backend whose restarts a request should wait out.

### Statistics on disk

- `[stats]` writes `requests-YYYY-MM-DD.jsonl` (UTC dates) owner-only under
  `stats.dir`: request id, time, requested and routed model and how the name
  matched (`exact`, `alias` or `default`), backend, upstream model, stream flag,
  status, attempts and whether one of them re-sent the request with a
  re-acquired credential, latency, time to first byte
  ([as the console defines it](console.md)), duration, bytes, outcome
  (`complete`, `error`, `client_disconnected`, or `asked_to_resend` for a
  request refused for its [message thread](claude-code.md#message-threads),
  which no figure counts) and token usage (input, output, cache read, cache
  write; input or output is `null` when the backend did not give it, as in a
  stream cut before its end). Message content, error bodies and headers are
  never written. Daily files older than `stats.retention` are deleted with the
  body log sweep. `count_tokens` and `/v1/models` are not counted.

### Intercepting

- `[intercept]` adds a second listener that Claude Code uses as its HTTPS proxy,
  for sessions that cannot take `ANTHROPIC_BASE_URL`. Setup, what it does to
  each request, and the kill switch are in [Intercepting](intercept.md).
- `listen`: default `127.0.0.1:8788`. Any address is accepted. The listener
  has no authentication, so on a non-loopback address everyone who reaches it
  can use it as a proxy to any host and use the `[[models]]` backends on their
  credentials; bind one only on a LAN you trust. `env --intercept` prints
  `localhost` for an address that binds every interface.
- `allow`: the peers served besides loopback ones, as addresses or CIDR
  ranges (`"192.168.1.0/24"`, `"fd00::/8"`, `"192.168.1.50"`). A connection
  from anyone else is answered 403 and closed, with a `WARN`. Empty, the
  default, serves every peer. A reload applies it to the next connection.
- `ca_dir` holds the CA `anthroxy intercept init` creates (`ca.pem`, and
  `ca.key` owner-only) and the kill switch's `tunnel` file. Default
  `~/.config/anthroxy/intercept`; a leading `~/` is the home directory. The
  router does not start with `[intercept]` and no CA there, and `check` reports
  it.
- `origins` maps `api.anthropic.com` or `claude.ai` to another `http://` or
  `https://` origin, which that host's relayed requests and tunnels go to
  instead. It exists for tests and mirrors. Relayed requests use the
  `[upstream]` connect timeout, `ca_certificate` and a backend `proxy` named for
  the same origin, and no total timeout.

### Reloading

- Edits take effect on `SIGHUP` (`kill -HUP <pid>`, `anthroxy service reload`,
  or the console's Reload button): models, backends, credentials, token, body
  capture and upstream settings swap atomically; in-flight requests finish on
  the old configuration. `server.listen`, `intercept.listen`, `intercept.ca_dir`,
  adding or removing `[intercept]`, and the log level and format need a
  restart instead, and a reload that changes one of them says so. So does a new
  value in a variable or the `env` file, without being reported: a process keeps
  the environment it started with. A file that fails to load leaves the running
  configuration untouched and logs the error.

## What Claude Code decides for itself

Three things users often try to fix here cannot be fixed here: which models
reach the `/model` picker (ids must contain `claude` or `anthropic`), whether
MCP tool definitions are sent up front (`ENABLE_TOOL_SEARCH`), and the model
names Claude Code reaches for on its own for session titles and small tasks
(give a model those names as `aliases`, or set `routing.default_model`). The
context window its gauge believes is decided there too, from the settings and
variables it is given; `context_window` above is how the router hands it a
model's window. See [What Claude Code decides](claude-code.md).
