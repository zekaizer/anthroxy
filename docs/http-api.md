# HTTP interface

What the router answers, and what it says when something fails. Claude Code
needs none of this to work; it matters when you drive the router from a script
or debug a response by hand.

| Route | Auth | Behaviour |
| --- | --- | --- |
| `GET /healthz` | no | `{"status":"ok"}` |
| `HEAD /api/hello` | no | 200, empty. Claude Code's connection-warming probe at startup. |
| `GET /`, `GET /ui/` | no | The web console page (no data; the page asks for the token). |
| `/api/*`, except `HEAD /api/hello` | yes | The console's data and actions; see [The web console](console.md). |
| `GET /api/intercept/desktop.ps1?host=H` | yes | The PowerShell script `anthroxy intercept desktop-script --host H` prints, as an attachment ([Intercepting](intercept.md#windows)). Without `host`, the address the listener binds. 404 without an intercepting listener. |
| `GET /v1/models`, `GET /v1/models/{id}` | yes | The configured models, Anthropic list format. A model with a `context_window` in the configuration states it as `context_window` and `runtime.max_input_tokens`, the fields a live model's row carries its listed window in. |
| `POST /v1/messages`, `POST /v1/messages/count_tokens` | yes | Routed by the body's `model`; path and query forwarded unchanged. On an `openai` backend, `/v1/messages` is translated and sent to `/v1/chat/completions`; `count_tokens` is 404. |

Auth is `x-api-key: <token>` or `Authorization: Bearer <token>`; failures are
401 in the Anthropic error format. Every response carries `x-request-id`;
proxied ones also carry `x-anthroxy-backend`, `x-anthroxy-model` and
`x-anthroxy-upstream-model`.

The router serves at most 1024 connections at once; a further one is accepted
when a slot frees. A request head has 30 seconds to arrive, and a `/v1` body
two minutes. Connections carry TCP keepalive on both hops, so a peer that
vanished without closing frees its slot within a few minutes.

Errors the router produces are
`{"type":"error","error":{"type":…,"message":…},"request_id":…}`: 400 for a body
that is not a JSON object, has no `model`, or nests deeper than the router can
rewrite, 404 for an unknown model (listing the configured ones), 408 for a body
that has not arrived whole two minutes after its head, 413 over
`server.max_body_bytes`, 502 when a backend is unreachable, redirects (the
router will not follow one, and neither should Claude Code), its credential
cannot be obtained, or its `header_command` fails, and when an `openai`
backend's answer cannot be translated or its `finish_reason` is `abort`. Backend
errors are relayed with their status, and an Anthropic backend's body
byte-for-byte: Claude Code recovers from some rejections by matching the
backend's wording. A `passthrough` backend's response is never touched. An
`openai` backend's error body is always converted to an Anthropic error document
carrying the backend's own message (type from the status); a failure in the
middle of its stream is one `error` event, and so is a stream that ends with
neither a `finish_reason` nor `[DONE]` or whose `finish_reason` is `abort`: no
`message_stop` closes a message that was cut short. A backend's response
headers, `retry-after` and `x-should-retry` included, are relayed for every
backend kind; only hop-by-hop headers and `content-length` are dropped.

A context overflow is one exception (ADR-0025). When the router reads one in an
`openai` or `anthropic` backend's error response, or in an `openai` backend's
2xx error document whether the request streamed or not, the client gets HTTP
400 and `x-should-retry: false`, whatever the backend sent. The message starts
`prompt is too long: N tokens > M maximum` when the backend's words show a
prompt that fills the window, ``input length and `max_tokens` exceed context
limit: A + B > C`` when they show a prompt that fits and an output that does
not, and `prompt is too long: ` otherwise; the backend's words follow. An
Anthropic error document keeps every other field and its `content-type`. A body
from an `anthropic` backend that is not an Anthropic error document keeps its
bytes and `content-type`. Inside an `openai` backend's event stream the
overflow is an `error` event with the same message, on a 200. An `anthropic`
backend's event stream is relayed as it came.

A refusal of images is another exception (ADR-0026). A `/v1/messages` request
that holds an image, for a model declared `images = false`, is refused by the
router itself, and so is one that an `openai` or `anthropic` backend refuses in
words the router knows. The client gets HTTP 400, `x-should-retry: false` and
the message `<model> does not support image input.`, or
`Could not process image` when its `User-Agent` does not name Claude Code
2.1.354 or later. The backend's own words are in the console. Inside an `openai`
backend's event stream the refusal is an `error` event with the backend's words.

A message thread is the third (ADR-0027). The router itself refuses a request
routed to an `openai` or `anthropic` backend whose body sets a top-level
`thread` to anything but `null`, on `/v1/messages` and
`/v1/messages/count_tokens` alike. Inside an intercepted connection it refuses
one on a path that starts with `/v1/messages/threads` too. The client gets HTTP
400, `x-should-retry: false`, and an `invalid_request_error` whose `error` also
carries `"details": {"error_code": "thread_unsupported_request"}`, the code the
Anthropic API answers for a model that keeps no threads. A `passthrough`
backend gets `thread` as sent.

The 502 for a backend the router gave up connecting to (refused, timed out, a
name that does not resolve, a failed TLS handshake) carries
`x-should-retry: false`, so that Claude Code shows its message at once
(ADR-0030). No other 502 of the router's own does, and neither does that of a
`passthrough` backend.

With `[intercept]`, a second listener accepts `CONNECT` and plain-HTTP
requests in absolute form, which it forwards to their host unread (a head
over 8 KiB is 431, anything else 405), and serves `api.anthropic.com` and `claude.ai` itself inside the
connection; see [Intercepting](intercept.md). Requests it relays are answered
by the host. Its own errors use the format above: 502 when the host cannot be
reached or the request asks for a protocol upgrade, and the body errors above
for a routed `/v1/messages`.

Also see [Configuration](configuration.md) for `server.token` and
`server.max_body_bytes`, and [The web console](console.md) for the `/api/*`
routes.
