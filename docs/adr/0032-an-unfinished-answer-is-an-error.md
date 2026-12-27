# 0032. An unfinished answer from an `openai` backend is an error

## Status

accepted

Supersedes ADR-0010's rule that an end of stream without `[DONE]` closes a
message that was opened.

## Context

A Chat Completions stream ends with a chunk that carries a `finish_reason` and
then `[DONE]`. A server that stops half way, or a proxy that closes the
connection cleanly, leaves both out. The router closed the message anyway, with
`end_turn`, so Claude Code took half an answer for a whole one, and half a tool
call for a call.

vLLM also passes on `finish_reason: "abort"` for a request its engine gave up.
The router mapped every reason it did not know to `end_turn`, this one too.

## Decision

- A stream that ends with neither a `finish_reason` nor `[DONE]` ends for the
  client with the `error` event of any other failure inside a stream, and
  without `message_stop`.
- `finish_reason: "abort"` is an error of the backend: that event in a stream, a
  502 for a document.
- One of the two ends is enough. A `finish_reason` without `[DONE]` and
  `[DONE]` without a `finish_reason` close the message as before, and so does
  any other unknown reason: servers differ in both, and those answers are whole.
- A backend with `kind = "anthropic"` is relayed as before. A stream of it that
  ends without `message_stop`, or an answer without a `stop_reason`, which is how
  vLLM ends one it aborted there, is an error in the console, the recording and
  the statistics only.

## Consequences

- The client can tell a cut answer from a finished one and act on it, which may
  mean sending the request again.
- A server that never sends either end fails on every streamed answer, where it
  used to work. Whether such a server exists was not looked into.
