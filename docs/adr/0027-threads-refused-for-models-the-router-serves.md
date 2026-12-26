# 0027. A model the router serves refuses threads in words the client acts on

## Status

accepted

Supersedes, for a request that carries a thread, ADR-0005's rule that an error
document the router writes holds `error.type` and `error.message` and nothing
else. The rest of ADR-0005 stands.

Extends ADR-0023's rule for which intercepted requests take a route, from two
paths to every path under `/v1/messages`.

## Context

Claude Code 2.1.358 uses message threads when it talks to `api.anthropic.com`,
which it does through `[intercept]` and not when `ANTHROPIC_BASE_URL` names the
router. The desktop app 20.3155.1 runs the same Claude Code and does the same.
A threaded request carries a top-level `thread`: `{"type": "create"}` with the
whole conversation, or `{"type": "continue", "previous_message_id": ...}` with
only what followed that response. A continue sent on a tool step holds the tool
result alone, and no `tools`. The API keeps the rest of the thread.

The router keeps no thread state, and neither does any backend it routes to. An
`anthropic` backend receives the continue as it came and reads it as a
conversation of one tool result. An `openai` backend's codec drops the field.
Either way the model answers without the conversation, or the backend refuses
the request. Measured with a backend that answers each request as it reads: the
client sent the same continue again, then the turn failed.

The API says a model keeps no threads with HTTP 400, an `invalid_request_error`
document, and `error.details.error_code` set to `thread_unsupported_request`.
Measured on Claude Code 2.1.358 and the desktop app 20.3155.1 against a backend
that answers a threaded request that way with `x-should-retry: false`:

- The client sends the same turn again without `thread`, and sends that model
  no `thread` for the rest of the session. That costs one refused request per
  model per session, whether the refused request was a create or a continue.
- Anthropic models in the same session keep their threads.

The other answers measured cost more or rest on less:

- A 400 without the code, or a 404 with `thread_not_found`, makes the client
  create a new thread for that one request. It tries a continue again at the
  next tool step, so every step costs one refused request.
- Response ids that do not start with `msg_` keep the client from ever sending
  a continue. Nothing documents that check.

Claude Code 2.1.358 is also built to continue a thread by its URL,
`/v1/messages/threads/<id>/messages`, under beta `message-threads-2026-12-01`.
It was not seen doing so and nothing documents it, so what the body of such a
request holds is not known. ADR-0023 routes `/v1/messages` and
`/v1/messages/count_tokens` and relays the rest, so a request on that URL for a
model the router serves would take its conversation to Anthropic, which does not
know the model.

## Decision

- Inside an intercepted connection, a `POST` to `api.anthropic.com` on
  `/v1/messages` or any path under it takes its route when its `model` is a
  `[[models]]` id or alias. It is never relayed to Anthropic. A path the router
  does not know reaches an `anthropic` or `passthrough` backend as it came, and
  is a 404 for an `openai` backend.
- A request belongs to a thread when its body has a top-level `thread` that is
  not `null`, whatever it holds, or its path starts with
  `/v1/messages/threads`. The beta header is not read.
- A threaded request routed to an `openai` or `anthropic` backend is answered by
  the router itself, and the backend receives nothing. This holds on the main
  listener and inside an intercepted connection.
- That answer is HTTP 400 with `x-should-retry: false`, `x-anthroxy-backend`,
  and an `invalid_request_error` document whose `error.details.error_code` is
  `thread_unsupported_request`. Its message names the model and says to send
  the conversation without `thread`.
- A `passthrough` backend's requests are relayed as they came, `thread`
  included, since its origin may keep threads.
- The router does not remove `thread` from a request, and keeps no thread
  state.

## Consequences

- A local model works in a session that threads its Anthropic models. The
  Anthropic models keep their threads, and a local model gets the whole
  conversation with every request.
- Each session costs one refused request per model the router serves. It is in
  the statistics and the console as a failed one.
- An `anthropic` backend that keeps threads itself, such as the Anthropic API
  behind an API key, loses them.
- A new value or shape of `thread`, a new beta, and a new path under
  `/v1/messages` need no change here. A conversation API outside `/v1/messages`
  would: its requests are relayed.
- A request that names no `model` is relayed. On a thread URL that can only be a
  thread Anthropic keeps, as long as a thread is created by a request that names
  its model: the router refuses to create one for a model it serves.
- The recovery depends on Claude Code acting on `thread_unsupported_request`,
  measured for `thread` in the body and not for the URL. If a version stops
  doing so, a local model's tool steps fail as they did before, and the client
  has to be measured again.
