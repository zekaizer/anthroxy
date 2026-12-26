# anthroxy

[![CI](https://github.com/zekaizer/anthroxy/actions/workflows/ci.yml/badge.svg)](https://github.com/zekaizer/anthroxy/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/zekaizer/anthroxy?sort=semver)](https://github.com/zekaizer/anthroxy/releases/latest)

One endpoint for Claude Code in front of several backends. Point Claude Code at
the router once; every model you configure shows up in its `/model` picker, and
switching between them takes effect on the next request without restarting the
session.

```
Claude Code ──► anthroxy ──┬──► vLLM              (Qwen, …)
 one URL,      routes by   ├──► LM Studio         (local models)
 one token     `model`     └──► api.anthropic.com (rotating OAuth token)
```

A backend can speak the Anthropic Messages API or the OpenAI Chat Completions
API — the router translates the latter in both directions, streaming, tool
calls, images and reasoning included, so Claude Code uses it like any other
model.

Each backend carries its own credential: none, a static key, an environment
variable, or a command that is re-run as the token expires. A gateway that
wants every request signed (an issue time, a nonce, a body hash) gets its
headers from a script of yours run for each attempt. Claude Code only ever
holds one static router token.

Everything that happens is visible: a request id on every response and log line,
a browser console showing requests in flight and recently finished with their
errors and hints, per-model statistics on disk, and an optional on-disk record
of the exact bytes each request and response carried.

## Install

**Linux x86_64 (WSL2 included), no toolchain needed** — every release ships a
fully static executable:

```sh
curl -fsSLO https://github.com/zekaizer/anthroxy/releases/latest/download/anthroxy-x86_64-unknown-linux-musl.tar.gz
tar -xzf anthroxy-x86_64-unknown-linux-musl.tar.gz
install -m 755 anthroxy-x86_64-unknown-linux-musl/anthroxy ~/.local/bin/
anthroxy --version        # prints the version and the commit it was built from
```

**From source** (Linux and macOS, Rust 1.85+ for edition 2024):

```sh
cargo install --path .        # or: cargo build --release && cp target/release/anthroxy ~/.local/bin/
```

Claude Code **2.1.152 or newer** on the client side: gateway model discovery
arrived in 2.1.129, and 2.1.152 added the recovery that lets a session switch
from a non-Anthropic backend back to Anthropic.

## Quick start

```sh
anthroxy init            # writes ~/.config/anthroxy/config.toml with a fresh token
$EDITOR ~/.config/anthroxy/config.toml
anthroxy check           # validates the file and probes every backend
anthroxy serve           # starts the router (Ctrl-C to stop)
anthroxy env             # prints the variables Claude Code needs
anthroxy claude          # or: starts Claude Code with them, once the router answers
```

A configuration with one local backend and one model is enough to start:

```toml
[server]
listen = "0.0.0.0:8787"          # 0.0.0.0 so the Windows host reaches a WSL2 router
token = "…"                      # what Claude Code sends as ANTHROPIC_AUTH_TOKEN

[backends.lmstudio]
url = "http://127.0.0.1:1234"
kind = "openai"                  # omit for a backend that speaks the Anthropic Messages API

[[models]]
id = "local-claude"              # what Claude Code sees and sends
backend = "lmstudio"
upstream_model = "gemma-4-e2b-it-qat"     # what the backend calls it
display_name = "Gemma (local)"            # /model picker label
```

`check` tells you whether each backend answers, each credential works and each
upstream model name exists:

```
✓ ~/.config/anthroxy/config.toml  valid: 2 backend(s), 3 model(s), listening on 0.0.0.0:8787

Backends
  ✓  claude  https://api.anthropic.com
       credential: command `cat ~/.claude-token` (refresh 5m, timeout 10s) (sk-a…ZwAA)
       GET /v1/models → HTTP 200 in 612 ms, 11 model(s)
  ✓  lmstudio  http://127.0.0.1:1234
       credential: none
       GET /v1/models → HTTP 200 in 4 ms, 5 model(s)

Models
     id           backend   upstream model      picker label             aliases
  ✓  gemma-local  lmstudio  gemma-4-e2b-it-qat  Gemma 4 E2B (LM Studio)  claude-haiku-4-5
  !  typo-model   lmstudio  does-not-exist      typo-model               -
  ✓  sonnet       claude    claude-sonnet-5     Sonnet 5                 -
  ✓ upstream model listed by the backend, ! not listed (check the name), - backend gave no list
  unknown model ids → gemma-local
```

Then, in the shell that runs Claude Code:

```sh
export ANTHROPIC_BASE_URL='http://localhost:8787'
export ANTHROPIC_AUTH_TOKEN='<token from the config>'
export CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY='1'
export CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT='1'
export ENABLE_TOOL_SEARCH='auto'          # keep MCP tools out of the context
export ANTHROPIC_MODEL='local-claude'     # the model Claude Code starts with
claude
```

`anthroxy env --format powershell` prints the same for the Windows host;
`--format json` prints an `"env"` block for `~/.claude/settings.json`, with
`modelSettings` beside it when a model declares its window.

Two surprises are worth knowing before the first session: **a model id that
contains neither `claude` nor `anthropic` never reaches the `/model` picker**,
and **Claude Code assumes one context window for every model it does not
recognise**, 1M from Claude Code 2.1.323 on and 200k before. A `context_window`
of 100000 or more on a `[[models]]` entry gives that model its own window.
`anthroxy claude` passes it to Claude Code as a setting, which Claude Code reads
from 2.1.288 on, and `anthroxy env` prints it for a session started another way.
Both are decided inside Claude Code, not by the router — [What
Claude Code decides](docs/claude-code.md) explains them and the rest.

## Beside a Claude subscription

The setup above puts the router in Anthropic's place. To keep a subscription
login and add local models next to it, in Claude Code or the desktop app, let
the router be their HTTPS proxy instead. Add to the configuration:

```toml
[intercept]
listen = "127.0.0.1:8788"
```

```sh
anthroxy intercept init                  # its certificate authority, once
anthroxy serve                           # restart it if it was running
anthroxy claude --intercept              # one session through it
anthroxy env --intercept --format json   # or: the settings for every session
```

A request for a `[[models]]` id takes its route. Everything else goes to
Anthropic unchanged, under your own login. For the desktop app on Windows,
`anthroxy intercept desktop-script` prints a PowerShell script that sets the app
up, and undoes it with `-Undo`.

A client set up this way has no other way out: while the router is down it
reaches nothing, Anthropic included. [Intercepting](docs/intercept.md) has the
details, and how to turn it off.

## Watching it run

Open `http://localhost:8787/` (or whatever address Claude Code uses) in a
browser and sign in with `server.token`. The console shows credential freshness
and reload results, requests in flight and recently finished with their errors
and configuration hints, charts and per-model statistics, a test request, a
probe of every backend from inside the running process, and the body recordings.
See [The web console](docs/console.md).

## Commands

| Command | Purpose |
| --- | --- |
| `serve [--listen ADDR] [--body-dir DIR]` | Run the router. `SIGHUP` re-reads the configuration without dropping connections. |
| `check [--no-probe] [--timeout 10s]` | Validate the file, acquire each credential, call `GET /v1/models` on each backend, flag upstream model names the backend does not list. Exit 1 on any problem. |
| `credential [BACKEND…] [--as-service] [--reveal]` | Run each backend's credential command the way the router runs it and report what came back. Exit 1 on any problem. |
| `models` | The model table: id, backend, upstream name, picker label, aliases. |
| `init [--force] [--stdout]` | Write (or print) a commented configuration with a fresh random token. |
| `env [--host H \| --intercept] [--format sh\|powershell\|json]` | Variables for Claude Code. |
| `claude [--host H \| --intercept] [CLAUDE ARGS…]` | Start Claude Code with the variables `env` prints, once the router (or the intercepting listener) answers; the rest of the line goes to `claude`. |
| `service install [--print] \| reload \| uninstall \| status` | systemd user service on Linux and WSL2. |
| `intercept init \| on \| off \| status` | The intercepting listener's CA and kill switch; `env --intercept` prints its variables. |
| `intercept desktop-script [--host H]` | A PowerShell script that sets up the Claude desktop app on Windows, the host of a WSL2 router included, to use that listener; run with `-Undo` it takes that back. |

Global options: `--config PATH`, `--log-level FILTER`, `--log-format text|json`.

## Keeping it running

```sh
anthroxy service install     # unit file, enabled, with linger so it survives logout
anthroxy service status      # ✓/✗ per check; exit 1 if anything is wrong
journalctl --user -u anthroxy -f
```

The service reads the variables your configuration names from `env` beside it,
not from your shell profile.

On WSL2 this needs systemd enabled in the distribution, and
`%USERPROFILE%\.wslconfig` with `[wsl2] vmIdleTimeout=-1` so Windows does not
shut the VM down. See [Running and debugging](docs/operating.md), which also
covers logs, credential problems and recording the exact bytes of an exchange.

## Documentation

- [Configuration](docs/configuration.md) — every key, credentials, headers
  from a command, `drop_fields`, private CAs and proxies, reloading.
- [What Claude Code decides](docs/claude-code.md) — the picker filter, the
  context window, MCP tool loading, the environment variables that matter.
- [The web console](docs/console.md) — what each tab shows and does.
- [HTTP interface](docs/http-api.md) — routes, authentication, response headers,
  error bodies.
- [Running and debugging](docs/operating.md) — the service unit, logs,
  credential debugging, body capture.
- [Translation](docs/translation.md) — how an OpenAI backend is served.
- [Intercepting](docs/intercept.md) — the router as Claude Code's HTTPS proxy,
  for desktop app sessions that keep the subscription and add local models.
- [Decisions](docs/adr/) — why the router is built the way it is.

## Development

```sh
cargo build
cargo test                                   # unit + integration (mock backends) + CLI tests
cargo clippy --all-targets -- -D warnings
cargo fmt
```

`src/lib.rs` is the library and `src/main.rs` only parses the command line;
`CLAUDE.md` describes the module layout and the rules a change is held to.
