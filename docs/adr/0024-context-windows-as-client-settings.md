# 0024. Context windows declared once and passed to Claude Code as settings

## Status

accepted; that the intercepting listener's settings carry no window superseded
by ADR-0029

## Context

Claude Code compacts a conversation, and draws its context gauge, from the
window it believes the model has. The models behind the router differ: Claude
through Amazon Bedrock accepts 1M tokens, other models 256k, a local model far
less. For an id it does not recognise Claude Code assumes one window for all of
them: 200k before 2.1.323 and 1M since, or `CLAUDE_CODE_MAX_CONTEXT_TOKENS`
when set. Under the 200k assumption a 256k model compacts early. Under the 1M
one it compacts only after its backend has refused the conversation.

Claude Code cannot learn a window from the gateway. Discovery keeps `id`,
`display_name` and `description` of each `GET /v1/models` row and drops the
rest (2.1.332 source). It reads a per-model window only from settings:
`modelSettings.<model id>.autoCompactWindow`, in any settings source including
the JSON given to `claude --settings`, from 2.1.288 on. Entries for different
ids from different sources apply together. The value counts only from 100000
up to the assumed window. Measured on 2.1.341 with 256000 for an unrecognised
id: `/context`, the status line's `used_percentage` (2.1.336 and later) and
proactive compaction all follow it.

`CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT=1` stops proactive
compaction for an unrecognised id that has no `modelSettings` entry. Measured
on 2.1.341 with `CLAUDE_CODE_MAX_CONTEXT_TOKENS=256000`, Claude Code compacted
by itself at about 223000 without the variable. With it, requests reached
263,922 tokens and compaction waited for the backend's refusal. An id with an
entry compacted by itself either way. Under an assumed window of 64000 and no
variable, Claude Code compacted every round or two and ended the turn as
thrashing.

Until now the console derived `CLAUDE_CODE_MAX_CONTEXT_TOKENS` from the
smallest window its last probe found among configured models. The value lived
in the running router's memory, so `anthroxy env` never printed it, and it held
every larger model to the smallest window.

## Decision

- `[[models]].context_window`, in tokens, optional and positive, is the one
  place a model's window is declared. A live model's window is the one its
  backend lists.
- `GET /v1/models` and `GET /v1/models/{id}` state a configured model's
  declared window in the fields a live model's row uses: `context_window` and
  `runtime.max_input_tokens`.
- `anthroxy env` prints a settings fragment beside the variables:
  `{"modelSettings": {<name>: {"autoCompactWindow": <window>}}}` for each model
  id and each of its aliases whose declared window is at least 100000. The JSON
  format puts it beside `env` in one `settings.json` object. The shell and
  PowerShell formats print it as a comment line of compact JSON.
- `anthroxy claude` passes the fragment as `--settings <json>` before the
  user's arguments. When those arguments already carry `--settings`, it passes
  them unchanged and says that the windows were not passed.
- `CLAUDE_CODE_MAX_CONTEXT_TOKENS` is the largest declared window, so that no
  model's entry is cut down to the assumed window.
- `CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT=1` is set only while no
  model declares a window of at least 100000, that is, while the fragment is
  empty.
- The console's environment view prints what `anthroxy env` prints, for the
  address the browser used. A probe no longer changes it. The probe's
  `[[models]]` snippet carries the window the backend listed, so a listed
  window becomes a declared one by pasting it.
- What is printed and passed for the intercepting listener (`env --intercept`,
  `claude --intercept`, the console's Intercept tab) does not change, with one
  difference. `claude --intercept` removes an inherited
  `CLAUDE_CODE_MAX_CONTEXT_TOKENS`, as it removes every other variable the
  gateway entry can set.

## Consequences

- A window below 100000 is listed and counts toward the largest, but Claude
  Code's gauge and compaction point for that model cannot follow it. The
  backend's refusal is what makes the client compact.
- A model that declares no window is assumed to have the largest declared one.
- Once a window of at least 100000 is declared, the enforcement variable is
  not set. A session that has only the variables, such as pasted exports or an
  IDE, compacts every unrecognised model at the largest declared window less
  Claude Code's reserve, before a refusal. A model that declares no window is
  compacted there too, so a model whose real window is larger has to declare
  it.
- The fragment is what makes a model with a smaller declared window compact at
  its own.
- While every declared window is below 100000, the enforcement variable stays,
  and every model compacts only after its backend refuses.
- A live model reaches the fragment only once it has a `[[models]]` entry.
- A session that `anthroxy claude` did not start gets the windows only when
  its settings carry the fragment.
- In a session that `anthroxy claude` starts, the window it passes replaces one
  that the user's own settings give the same id, such as the value
  `/autocompact` saves. Other keys under that id stay. Measured on Claude Code
  2.1.341, a user settings file with `autoCompactWindow` 300000 and
  `effortLevel` low for an id, and `--settings` with 120000 for the same id,
  gave `/context` 120k and requests with effort low.
- The effect needs Claude Code 2.1.288 for `modelSettings`, and 2.1.336 for the
  status line's percentage to follow it.
- A session through the intercepting listener keeps the window Claude Code
  assumes.
