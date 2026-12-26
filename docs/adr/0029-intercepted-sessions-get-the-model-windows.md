# 0029. Intercepted sessions get the declared model windows

## Status

accepted

Supersedes ADR-0024's rule that what is printed and passed for the
intercepting listener carries no window. The rest of ADR-0024 stands.

## Context

ADR-0024 hands each `[[models]].context_window` to Claude Code as a
`modelSettings` entry, but only for a session pointed at the router with
`ANTHROPIC_BASE_URL`. A session through the intercepting listener was left with
the window Claude Code assumes for an id it does not recognise. That is 1M from
2.1.323 on, so a 128k or 256k model was compacted only after its backend had
refused the conversation, or never when the backend cuts it without saying so.

Measured on Claude Code 2.1.358 in a subscription session through the listener:
`/context` read `18.3k / 1m` for a `[[models]]` id, and `19.9k / 131.1k` with a
`modelSettings` entry of 131072 for it.

A `modelSettings` entry applies to the ids it names. The two window variables
apply to every id Claude Code does not recognise, among them an Anthropic model
newer than the client.

## Decision

- `anthroxy env --intercept`, `anthroxy claude --intercept` and the console's
  Intercept tab carry the same `modelSettings` fragment as their gateway
  counterparts.
- They carry neither `CLAUDE_CODE_MAX_CONTEXT_TOKENS` nor
  `CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT`: the subscription's
  models keep what Claude Code knows of them.
- `/api/intercept` answers `settings`, the object for `settings.json`, in place
  of `env`.

## Consequences

- A local model in a subscription session shows its own window and compacts
  before its backend refuses.
- A model whose window is undeclared or below 100000 is still assumed to have
  1M, since Claude Code ignores a smaller entry.
- `anthroxy claude --intercept` now passes `--settings`, and leaves it out when
  the user's arguments carry their own, as ADR-0024 says.
- An alias that equals an Anthropic model id gets an entry. That model is
  already taken from the subscription by the alias.
