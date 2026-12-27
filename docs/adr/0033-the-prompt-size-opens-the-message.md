# 0033. The prompt size opens the message when a backend gives it early

## Status

accepted

Supersedes ADR-0010's "`message_start` with zero usage" for a backend that
reports usage with its first chunk.

## Context

`message_start` carries the prompt's token counts in the Messages API. A Chat
Completions server reports usage with its last chunk, so ADR-0010 opened every
message with zeros and put the counts into `message_delta`. vLLM started with
`--enable-force-include-usage` sends them on every chunk. Of a stream cut half
way the client, the console and the statistics then lost a prompt size the
backend had given.

## Decision

- When the first chunk carries `usage`, `message_start` carries its counts, by
  the mapping ADR-0010 defines for `message_delta`.
- Otherwise it carries zeros as before, and the router reads its own zeros as
  "not reported".
- `message_delta` reports the final counts as before.

## Consequences

- The client learns the prompt size at the start from such a backend, as it does
  from Anthropic.
- The counts of the chunks in between are not sent on.
