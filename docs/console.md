# The web console

A page served by the router itself, for watching it from any browser that
reaches it — the Windows host included, when the router runs in WSL2. Nothing
needs installing.

`http://<router>/` redirects to `/ui/`, a page embedded in the binary. It signs
in with `server.token`, or the variable's value when the file names one (kept in
the tab, or in the browser when "Remember" is ticked) and sends it as a header
on every call; there is no cookie. Anyone holding the token can use everything
on the page, including reloading the router and deleting recordings.

| Tab | What it shows and does |
| --- | --- |
| Overview | Version, uptime, configuration file; every reload with its trigger, result and settings that need a restart, plus a Reload button and a Restart button (marked when the last reload left settings that need one; see below); each backend's credential source, masked value, fetch time, reported expiry, next re-run and recent runs with errors, and its `header_command` with recent runs (the header names each set, never the values) and the last error; the model table; model names Claude Code sent that nothing serves (404, or served by `routing.default_model`) with an `aliases` fragment; the configuration in force with secrets redacted, and for a backend or model that names a preset in `emulate`, that preset with the value of each of its variables. |
| Requests | Requests in flight (the prompt or step each sends, elapsed time, how long ago its last byte came, status, model, time to first token, bytes) and the last 200 finished, the last to end first (when each ended, status, attempts and outcome with its error; model, backend and upstream model; time to first token, duration, whole prompt and output tokens, output speed, what was read from cache; first byte and cache give way beside an open detail), filterable: `s3` is the session drawn as s3, a bare three-digit number the status alone, any other text is looked for in every field. The filter, "Errors only" and the sessions' numbers survive a reload of the page. Finished requests are grouped by turn: a bar above each run of one session's requests names its session, the turn's prompt (or the notice that woke the model), the effort its newest request asked for, and how many requests the run holds; each row says what it sends — `returns Read summary.rs`, or that it opens the turn — and names its effort only where it differs from the bar's. Another session's requests in between split a turn into several runs. A request's detail opens with how it ended — status, outcome, error, and the hints for it — then says who sent it (Claude Code's user-agent and `anthropic-beta` flags), what it asked for (turn, effort, thinking type and budget, `max_tokens`, how many messages, tools and system blocks, body size) and what came back (stop reason, prompt tokens split into new, read from cache and written, output tokens), and keeps the upstream error body. The hints: a `drop_fields` fragment for a field the backend rejects, a note instead when that field is one its `set_fields` puts there, `context_window` on the `[[models]]` entry for a context-window error, with the window as a fragment when the backend named one Claude Code takes (100000 tokens or more), where to look for an upstream model the backend, or a server behind it, does not know, or for a rejected credential. Its Newer and Older step through the list as filtered. For a request the router no longer holds, the detail leads to its recording. Rows being read stay drawn while others come in above them, and coming back to the tab finds the list where it was left. A 404 for a model no route serves hints at the `aliases` line that would serve it, as a fragment when `[[models]]` has one entry. A request refused for its [message thread](claude-code.md#message-threads) ends as `asked to resend`, not as an error: Claude Code sends the same turn again without the thread, as a request of its own. |
| Statistics | Charts over 24 hours (per hour), 7 days (per 6 hours), 30 days or everything kept (per UTC day): requests with errors, tokens (prompt, prompt from cache, output), time to first token p50/p95 and output speed, each with a hover readout and a table view. Below them, per model and per UTC day: requests, errors, retries, client disconnects, first-token and duration p50/p95, input, output, cache read and cache write tokens, cache hit rate, output tokens per second; fallback and credential re-send counts (a re-send after a 401/403 is not counted as a retry), and the model names no route serves with the default model that took them or none for a 404. A request that ended as `asked to resend` is in none of these figures; the one that follows it is. |
| Tools | A test request (model, prompt, stream) through the full route, under a session id of its own so that a backend reading `x-claude-code-session-id` is sent one, answered with status, timings, tokens and text; a probe of every backend from inside the running process (credential, route — direct or through its proxy — the request headers the router set with backend-forced values and the credential masked, the response headers, and model list, with context lengths from `max_model_len`, `loaded_context_length` and similar fields, or LM Studio's `/api/v0/models`) and a `[[models]]` fragment per listed model, carrying its window as `context_window` when the backend listed one; Claude Code's variables for the address the browser used, with `CLAUDE_CODE_MAX_CONTEXT_TOKENS` set to the largest `context_window` declared on `[[models]]` and the `modelSettings` fragment `anthroxy env` prints (a probe changes neither), and the `anthroxy claude` line that starts Claude Code with them on the router's machine (`--config` when the file is not the default one). |
| Recordings | The body log newest first, in the order the router recorded it, a request Claude Code sent again unchanged folded under the one it repeats. Each row says what its request sends: the prompt for the one that opens a turn, what it answers instead for every request after it — `returns Read summary.rs` for the tool results it carries back, with a hint from each call, or the notice that woke the model. A second rail, neutral beside the session's coloured one, runs down the turn a row belongs to and is notched where the turn begins; only that row repeats the turn's prompt, and the rows under it carry the time since it. With message count, whether it asked for a stream, and Claude Code session (a session filters the list to its requests), model, status, outcome and size, filterable; delete one or all. An entry opens with what it sends, the prompt of its turn, its route, result and token usage — the tokens of a large recorded stream once asked for — and steps to the newer or older entry of the list, saying when that list is filtered, and each of its files reads either whole with every value as recorded, JSON laid out in lines (Raw), or in sections. A request's sections: the turn, as its prompt with what followed it, every message (what it `calls` or `returns`, system reminders and Claude Code's own notices folded, each tool call with its text fields as they were sent and linked to its result, which says the file or command the call named), system blocks, tools grouped into built-in and one group per MCP server, the remaining parameters, each with its size, and, on request, a comparison with an earlier request of the same Claude Code session in the order a prompt cache reads them (tools, system, messages): how much of the prefix they share, counted in whole tools, system blocks and content blocks, the lines where the two texts first part, and the messages after it. It offers up to five earlier requests, those to the same backend and model first, then of the same turn, then nearest in length, and says when another backend, model or request format shares no cache with this one; Find narrows every section to the items holding a text and marks it, cuts a long text to the lines around the first hit, and opens a message it found in the full list. A response is replayed into its final content, stop reason, usage and any error; the meta file lists its fields and headers. Both Messages and Chat Completions exchanges read this way. |
| Intercept | A setup guide that judges each step by what the listener saw — the listener (a warning, with an `allow` line built from the peers that connected, when it serves a LAN with no list), Claude Code pointed at it (the `anthroxy claude --intercept` line for one session, the settings for every session; done once a request came through, a warning when connections ended without one), a local model used, and, optional, the desktop app on Windows (a script to download, the command that runs it and the one that takes it back) — with the values to copy at each step; without `[intercept]`, the table to add, `intercept init` and the restart. With `[intercept]` (ADR-0023): the switch, with a button that turns it off or on as `anthroxy intercept off|on` does, and the clients whose refused certificate turned a host into a tunnel for their address, with a button that terminates them again; the listener's address and the peers it serves; since the router started, connections terminated per host, tunnelled, forwarded as plain HTTP, refused by `allow`, rejected and whose handshake failed, and requests routed and relayed per host; each model list's last answer (rows added, passed through unchanged, or its status); the CA's directory and SHA-256 fingerprint with a download of `ca.pem`, and the leaves issued; the peers that connected, newest first. |

Time to first token, on every tab, runs from the request's arrival to the first
content of an event stream, or to the first byte of any other answer. A
`message_start`, a ping, a keep-alive comment or a block opened empty does not
count: LiteLLM and vLLM send them while the prompt is still being read. A stream
that produced no content has none. Output speed is the output tokens over the
time from there to the end, for a streamed answer that completed; an answer that
arrives within 100 ms of its first content has none. Statistics lines written
before version 2 (`"v":1`) hold a stream's first byte of any kind, and both are
read into the same figures until those lines pass `stats.retention`.

Token counts are what the backend reported, and `–` or "not reported" is a count
it never gave: a stream cut before its end has a prompt at most, since the
output is known only at the end, and the zeros some servers open a stream with
are not a report.

Restart is for what a reload cannot apply: `server.listen` and logging. The
router reloads the file first, as a gate: a file that does not load, or a new
`server.listen` it cannot bind, refuses the restart with the reason (409), and
the router runs on as the reload left it. Past the gate it answers 202, stops
as on `SIGTERM` (requests in flight get the same grace) and runs its own
command line again in the same process, so a systemd unit sees no exit. A
`SIGTERM` that arrives while it stops wins, and the process exits. The page
waits for the new process and says when it answers, or, for a moved address,
links to the console there. Unix only.

The page is served with a Content-Security-Policy that allows only its own
script, style and API calls. Requests the console sends are real: they reach the
backend, cost tokens and appear in the activity and statistics marked as coming
from the console. The in-memory lists (requests, reloads, credential runs, model
names) start empty on each restart; statistics and recordings are on disk.

API routes, all behind the token: `GET /api/status`, `GET /api/requests`,
`GET /api/requests/{id}`, `GET /api/stats?range=1d|7d|30d|all`, `GET /api/env`,
`POST /api/reload`, `POST /api/restart`, `POST /api/probe`, `POST /api/smoke`
(`{"model", "stream", "prompt"}`), `GET /api/recordings`,
`GET /api/recordings/{entry}/{file}`, `DELETE /api/recordings/{entry}`,
`DELETE /api/recordings`, `GET /api/intercept`, `POST /api/intercept/switch`
(`{"on"}`), `DELETE /api/intercept/refused`, `GET /api/intercept/ca.pem`,
`GET /api/intercept/desktop.ps1?host=H`.

The page's own design system is documented separately in
[console-design.md](console-design.md); that page is for changing the console,
not for using it.
