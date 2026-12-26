# What Claude Code decides before the router sees anything

anthroxy serves whatever Claude Code sends it, but several things a user blames
on the router are settled inside Claude Code, from the model name and
`ANTHROPIC_BASE_URL` alone, before a request exists. This page records those
decisions, so that a surprise here is not chased through `src/`.

Unless a claim says otherwise, it was read out of the Claude Code 2.1.278
bundle, and a measured claim names the version it was measured on. Builds from
2.1.339 on embed bytecode only, so the newer claims were measured on 2.1.341
against a scripted mock backend, read from the 2.1.332 source, or taken from
Claude Code's official documentation and changelog, and each says which. Claude
Code changes often. Treat a detail that no longer matches as out of date, not as
a bug in the router.

## Discovery: which models reach the `/model` picker

Claude Code fetches the picker's rows itself. All four must hold or it never
asks:

- `CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY` is set
- the provider is first-party (not Bedrock, Vertex or Foundry)
- `ANTHROPIC_BASE_URL` is set
- a credential exists — `ANTHROPIC_AUTH_TOKEN`, an `apiKeyHelper`, or an API
  key. Unset all three and discovery is skipped, silently as far as the picker
  is concerned.

The call is `GET {base}/v1/models?limit=1000`, with
`anthropic-version: 2023-06-01`, the credential, and any
`ANTHROPIC_CUSTOM_HEADERS` (which override a default header of the same name).
It times out after 3s (`CLAUDE_CODE_GATEWAY_MODEL_DISCOVERY_TIMEOUT_MS`) and
treats a redirect as a failure.

Of each entry Claude Code keeps **`id`, `display_name` and `description`, and
nothing else**. `context_window` is read and dropped here — this is why a window
served in the catalog never reaches the gauge (see below).

Then the filter: an id must match `/(claude|anthropic)/i`, case-insensitively
and anywhere in the string. **A model named for what the backend calls it —
`grok-4.6`, `gemma-local` — is fetched and dropped without a message the user
sees.** If nothing survives, the previous cache is left as it was.

What survives is cached in `~/.claude/cache/gateway-models.json` against the
`ANTHROPIC_BASE_URL` it came from, and the picker uses it only while that URL
matches exactly, trailing slash and port included.

The filter governs the picker alone. Routing is untouched: an id the picker
never shows still serves every request that names it, whether through
`ANTHROPIC_MODEL`, `ANTHROPIC_CUSTOM_MODEL_OPTION` or `--model`. To be offered
as well as served, a model needs an `id` or `aliases` entry carrying `claude` or
`anthropic`.

## The context window: what the gauge believes

Claude Code sizes `/context`, the status line's percentage and its automatic
compaction by one window per model. An id it recognises gets that model's window
on the Anthropic API (official model configuration page). Any other id gets 200k
before 2.1.323 and 1M from 2.1.323 on (changelog, and measured on 2.1.341).

`CLAUDE_CODE_MAX_CONTEXT_TOKENS` replaces the assumed window for every id Claude
Code does not recognise. From 2.1.325 on, the variable covers an id starting
with `claude-` too (changelog), so this page's earlier advice to keep such ids
for Claude models no longer holds. Measured on 2.1.341 with the variable at
32768, reading the `contextWindow` that `claude -p` reports:

| Model id | Window |
| --- | --- |
| `claude-local`, `anthropic-local`, `qwen3-coder` | 32768 |
| `claude-local[1m]` | 1000000 (`[1m]` claims exactly 1M) |
| `claude-sonnet-4-6` | 200000 (recognised, so the variable is ignored) |

Claude Code reads a per-model window only from
`modelSettings.<model id>.autoCompactWindow`, in any settings source,
`claude --settings` included, from 2.1.288 on, and caps it at the assumed window
(official settings reference). A value below 100000 is ignored (measured on
2.1.341). The router writes an entry for the id and each alias of every model
whose `context_window` on `[[models]]` is at least 100000
([Configuration](configuration.md#models)). `anthroxy env` prints that
`modelSettings` fragment, `anthroxy claude` passes it as `--settings`, and both
set `CLAUDE_CODE_MAX_CONTEXT_TOKENS` to the largest declared window so that no
entry is capped below its own. The window `anthroxy claude` passes replaces one
the user's own settings give the same id, such as the value `/autocompact`
saves, and other keys under that id stay (measured on 2.1.341). A session
started another way needs the fragment in its own settings to give each model
its own window. With the variables alone, once a declared window reaches
100000, it compacts every unrecognised id at the largest declared window.

Measured on 2.1.341 with an entry of 256000 for an unrecognised id, `/context`
read `48.8k / 256k (19%)` instead of `48.8k / 1m (5%)`, and the status line's
`used_percentage` read 20 instead of 5. Compaction ran at about 223000, the
window less 13000 and less the smaller of the model's maximum output and 20000
(2.1.332 source), with no request refused. `used_percentage` follows the
auto-compact window from 2.1.336 on (official status line page), and
`context_window_size` stays the assumed window. A model with no entry, because
it declares nothing or less than 100000, is shown against the largest declared
window (measured through `anthroxy claude` with 32768 beside 120000).

`CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT=1` (2.1.223 and later,
official environment variables page) stops proactive compaction only for an
unrecognised id with no entry. Such a model compacts only after its backend
refuses the conversation. Measured on 2.1.341, the variable let requests reach
263,922 tokens under `CLAUDE_CODE_MAX_CONTEXT_TOKENS=256000`, did not stop
compaction for an id with an entry, and changed neither the display nor the
compaction after a refusal. Without it, under the same assumed window, Claude
Code compacted at about 223000 with no request refused. `anthroxy env` and
`anthroxy claude` set the variable only while no model declares a window of at
least 100000. Under an assumed window of 64000 and no variable, Claude Code
compacted every round or two and ended the turn as thrashing (measured).

A too-long refusal makes Claude Code compact. On HTTP 400 or 413 with
`prompt is too long`, it sends a summary request to the same model, with the
same `system`, `tools` and `max_tokens` and without the newest round, then
continues the turn by itself (measured on 2.1.341). A conversation far over the
limit can end the turn with `Prompt is too long`, and the next turn compacts
again and goes on (measured). Claude Code answers
``input length and `max_tokens` exceed context limit: A + B > C`` by resending
with `max_tokens` at `C - A - 1000` instead, and compacts only when less than
3000 would remain (2.1.332 source, measured). Three things slow the recovery,
measured on 2.1.341:

- A 5xx status. A refusal on HTTP 500 was resent 11 times over 171 s before
  Claude Code compacted, unless it carried `x-should-retry: false`.
- `x-should-retry: true`. A 400 carrying it was resent 8 times in about 75 s,
  without compacting in that time.
- No numbers. `prompt is too long: N tokens > M maximum` sizes the first summary
  request to M. Without numbers Claude Code drops one round per step and sends
  each refused step twice. A 110k conversation over a 40k limit took 12 refused
  summary requests that way, and none with numbers.

The router answers an overflow it recognises with HTTP 400 and
`x-should-retry: false`, unless an event stream has already begun. When the
backend's words give the numbers, the message is one of the two sized wordings
above, with the backend's sentence in parentheses
([Translation](translation.md#errors)). Measured end to end on 2.1.341, a
vLLM-style refusal on HTTP 500 left no gap over 0.1 s between Claude Code's
requests.

## A backend that cannot be reached

Claude Code takes a 502 as temporary and sends the request again about 10 times,
unless it carries `x-should-retry: false`. Under `claude -p` nothing is shown
until the last one has failed. Measured on 2.1.358 with the router in front of a
backend that cannot be connected to, under its default `[upstream]` settings:

| The backend | 502 without the header | 502 with `x-should-retry: false` |
| --- | --- | --- |
| refuses the connection | error shown after 193 s | after 0.9 s, one request |
| never answers the connection attempt | after 308 s | after 10.1 s, one request |

The router sends the header once it has given up connecting (ADR-0030), so the
time left is its own: `upstream.retries` for a refused connection,
`upstream.connect_timeout` for a silent host.

## Images on a model that takes none

Claude Code sends every image in the conversation again with each request, and
with the summary request of `/compact`. A model that takes no images therefore
refuses every turn after the first image, until the client leaves the images
out. It does so only for a refusal it can read, measured on 2.1.353 and 2.1.357
with a backend that refuses any request holding an image:

| The whole message of the 400 | 2.1.353 | 2.1.357 |
| --- | --- | --- |
| `<name> does not support image input.` | every turn fails | goes on without images |
| the same with anything after it | not measured | every turn fails |
| `Could not process image` | goes on without images | goes on without images |
| `<model> is not a multimodal model` (vLLM) | every turn fails | every turn fails |
| `image input is not supported - hint: …` (llama.cpp) | every turn fails | every turn fails |
| `Model does not support images. Please use a model that does.` (LM Studio) | every turn fails | every turn fails |

The first sentence came with 2.1.354 (changelog). After it, Claude Code tells
the user `This model can't read images. Switch models to use them.` and sends
that model no image until the conversation is compacted; the next image after
that is refused once more. A model selected later gets an image the user
attached, or one another model has already seen. An image that a tool returned
to the model that refused it does not come back. After
`Could not process image` no model gets the images again, and each new image is
refused once more.

The router answers with one of these two sentences, by the version in
`User-Agent`, when a model is declared `images = false`
([Configuration](configuration.md#models)) or its backend refuses images in
words the router knows ([Translation](translation.md#errors)).

To free a session stuck behind a router that does neither, select a model that
takes images, run `/compact`, and switch back (measured on both versions).

## Message threads

Claude Code 2.1.358 threads its requests when it talks to `api.anthropic.com`,
which it does through the intercepting listener, with beta
`message-threads-2026-08-12`. With `ANTHROPIC_BASE_URL` naming the router it
sends no thread. The desktop app 20.3155.1 runs the same Claude Code in its
Code sessions and behaves the same. A threaded request carries a top-level
`thread`: `{"type": "create"}` with the whole conversation, or
`{"type": "continue", "previous_message_id": …}` with only what followed that
response. A continue sent on a tool step holds the tool result alone, and no
`tools`; the API keeps the rest.

Measured with a backend that answers threaded requests of a three-tool turn as
follows:

| The answer to a threaded request | What the client does |
| --- | --- |
| The reply of a backend that reads the request as the whole conversation | The tool step's continue reaches it with one message and no tools. It answers without the conversation or fails; the client sends the same continue once more, then the turn fails. |
| HTTP 400, `error.details.error_code` `thread_unsupported_request`, `x-should-retry: false` | Sends the turn again without `thread`, and sends that model no `thread` for the rest of the session. Anthropic models in the same session keep their threads. |
| HTTP 400 without a code | Creates a new thread for that request, and tries a continue again at the next tool step. |
| HTTP 404, `thread_not_found` | The same. |
| Response ids that do not start with `msg_` | Never sends a continue. |

The client is also built to continue a thread at
`/v1/messages/threads/<id>/messages`, with beta `message-threads-2026-12-01`. It
was not seen doing so, and how it takes a refusal there is not known.

The router answers the second for every model it serves (ADR-0027). With
`--debug-file`, the client logs its decisions on lines that start `[tether]`.

## MCP tools: sent up front, or loaded on demand

Claude Code defers MCP tool definitions — sending a small `ToolSearch` tool and
loading definitions as they are needed — only where it believes the endpoint
forwards `tool_reference` content blocks. It does not believe that of an
`ANTHROPIC_BASE_URL` it does not recognise as first-party, and quietly sends
**every** MCP tool definition in every request instead. On a large MCP set that
is the dominant cost in the context: measured on one session, 150 tools at
114.4k tokens, 57% of a 200k window, before the conversation began.

`ENABLE_TOOL_SEARCH` in Claude Code's environment turns deferral back on: `auto`
once the definitions grow large, `auto:N` past N percent of the window, `true`
always. The same session then reported 804 tokens of MCP tools. Nothing needs
configuring on the anthroxy side: an Anthropic backend gets the blocks as they
came, and for an `openai` backend the router spells the referenced definitions
out in the tool result ([Translation](translation.md)).

What is on the wire, measured: the first request carries every deferred tool's
*name* in a system reminder and, in `tools`, only a `DeferredToolPlaceholder`
marked `defer_loading`. Claude Code runs `ToolSearch` itself and answers it
with `tool_reference` blocks; the referenced tools' full definitions appear in
`tools` from the next request on, still marked `defer_loading`. A deferred
tool that was never referenced is never sent.

A session on `api.anthropic.com`, which one through the intercepting listener
is, defers without the variable. Seen in the desktop app 20.3155.1 with Claude
Code 2.1.358: some of a connector's tools are offered from the first turn by
`tool_addition` blocks in a system message after the user's, with their
definitions in `tools` marked `defer_loading`. The client is also built to send
a definition inside such a block, and `tool_removal`. The router follows all
three for an `openai` backend and passes them on to an `anthropic` one.

Two model families are excluded whatever the setting: `claude-3-5-haiku` and
`claude-3-haiku`.

## Auto mode on a local model

In auto mode Claude Code has the server check an action before it runs: the
request carries a `safeguards` field and a `dangerous-tool-use-…` beta, and the
verdict comes back as `safeguard_results`. Only Anthropic's service gives one.
For a model on another backend there is none, and the router does not make one
up. The client then checks the action itself, with a request to a model of its
own choice, until 2027-02-16; after that date
[it no longer does](https://code.claude.com/docs/en/auto-mode-classifier-billing).
Measured on 2.1.358 with `-p`, the later date by moving the client's clock:

| Session | An action that needs the check, until 2027-02-16 | After it |
| --- | --- | --- |
| `ANTHROPIC_BASE_URL` names the router | The client checks it | Every one is refused |
| The same, with `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` | Every one is refused | The same (not measured) |
| Through the intercepting listener | The first is refused ("gave no verdict"), then the client checks the rest; a desktop session does the same | Every one is refused (from the documentation) |

Where someone can answer, the documentation says, the client asks for approval
instead of refusing.

- **An allow rule needs no check.** A command that matches a `permissions.allow`
  entry such as `Bash(cargo test:*)` runs in auto mode, after the date too. The
  other way is a mode without the check, such as Accept edits.
- **The client's own check goes to `claude-sonnet-5`**, or to the model
  `CLAUDE_CODE_AUTO_MODE_MODEL` names. It holds the user's messages and the
  command. Through the listener it goes to Anthropic under the user's login,
  whatever model the session runs on. With `ANTHROPIC_BASE_URL` it comes to the
  router; when that answers 404, the client asks the session's own model, with
  a prompt of about 145 kB for each check.
- **The router does not refuse the field.** Through the listener an HTTP 400
  that names `safeguards` or its beta stops the checks for good: every action
  that needs one is refused for the rest of the conversation.

## The billing line ahead of the system prompt

Claude Code puts a block of its own first in `system`, meant for Anthropic and
not for the model:

    x-anthropic-billing-header: cc_version=…; cc_entrypoint=…; cch=287dc; …

Measured with 2.1.358: in an intercepted subscription session `cch` is
different in every request; with `ANTHROPIC_BASE_URL` there is no `cch` and the
line stays the same through a session.

A server that caches prompt prefixes compares from the first token, so a line
that changes there makes it read the whole prompt again on every turn. Measured
on oMLX with a desktop session of 61k tokens: 82.6 s for the second request
through its Chat Completions API, 0.8 s once the line was the same.

- On a `kind = "openai"` backend the router leaves the block out.
- On a `kind = "anthropic"` backend it is relayed: the server may be one that
  reads it. oMLX's Messages API is not affected by it (0.4 s for a second turn
  either way); other servers were not measured.
- `CLAUDE_CODE_ATTRIBUTION_HEADER=0` makes Claude Code leave it out, for every
  model of the session, Anthropic's included.

## Other environment variables worth knowing

- `ANTHROPIC_CUSTOM_MODEL_OPTION` (with `_NAME`, `_DESCRIPTION`) puts a model in
  the picker without discovery — the way to offer an id the filter drops. Its
  `_SUPPORTED_CAPABILITIES` cannot declare a context window; it accepts only
  `thinking`, `adaptive_thinking`, `interleaved_thinking`,
  `mid_conversation_system`, `temperature`, `effort`, `max_effort` and
  `xhigh_effort`.
- `ANTHROPIC_DEFAULT_SONNET_MODEL`, `_OPUS_` and `_HAIKU_` name the models
  Claude Code reaches for on its own, for session titles and small tasks
  (`ANTHROPIC_SMALL_FAST_MODEL` is the deprecated name of the Haiku one).
  Setting them is the alternative to giving a model those names as `aliases`.
- `DISABLE_PROMPT_CACHING` for a backend that rejects `cache_control`,
  `DISABLE_INTERLEAVED_THINKING` for one that rejects that beta.
- `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` stops telemetry and other traffic
  that is not the conversation, for a closed network. With
  `ANTHROPIC_BASE_URL` it also leaves auto mode without a check on a local model
  ([above](#auto-mode-on-a-local-model)).
