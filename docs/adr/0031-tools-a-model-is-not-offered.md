# 0031. Tools a model is not offered

## Status

accepted

Extends ADR-0009, whose `drop_fields` reach no array.

## Context

Claude Code and the desktop app send tool definitions with every request, and a
small local model reads them all before it answers. Measured on the first turn
of a desktop session (Claude Code 2.1.358) that asked for "say ok": 61k tokens,
47% of a 131k window, and 80 to 84 s of prompt processing. The 59 tool
definitions were 122k of the request's 245k characters. Half of that was MCP
tools, 24k of it one browser server's.

Tool search loads definitions on demand, but built-in tools, and those a client
offers from the first turn, are sent in full. A tool switched off in the client
is off for the whole session, and a session on this router moves between models,
some of which have room for it.

A request names a tool in its `tools`, in a system message that adds or
withdraws it (by name or with a definition of its own), in `tool_choice`, and in
the calls and results of the conversation.

## Decision

- `[[models]].drop_tools` lists the tools a model is not offered. An entry is a
  tool name, or a prefix ending in `*`; case counts. An empty entry, and a `*`
  anywhere but at the end, is a configuration error.
- It belongs to the model and not the backend: how long a prompt may be depends
  on the model, and one backend serves several.
- It applies to `/v1/messages` and `/v1/messages/count_tokens` for `anthropic`
  and `openai` backends, on the Messages body, before that is relayed or
  translated. A `passthrough` backend's requests are not touched: no
  `[[models]]` entry may name one.
- What goes: the matching entries of `tools`, and the `tool_addition` and
  `tool_removal` blocks of system messages for a matching tool. A system message
  left with no content goes too. A `tools` left empty goes with `tool_choice`,
  since servers refuse an empty one.
- The tool `tool_choice` names is kept, since the client asks for that call.
- Calls and results already in the conversation stay, a `tool_reference` in a
  result included. So do references to an MCP connector's tools and toolsets.
- A request with nothing to remove is not rewritten because of this key.

## Consequences

- The prompt is shorter by the definitions dropped, for that model alone.
- It is not a permission. The client still has the tool and still names it in
  its own text, so a model that calls it anyway gets it run.
- The Anthropic API refuses a request in which a `tool_reference` names a tool
  that `tools` lacks. A backend that resolves references the same way refuses a
  conversation in which tool search found a dropped tool. An `openai` backend
  is sent the name alone.
- The names are the client's and may change with its version. An entry that
  matches nothing is not reported.
- The body log holds the request as sent, so a dropped tool is not in it.
- Requests for a model with the key cost a JSON parse, as with `drop_fields`.
