# 0025. A context overflow is reported as the Anthropic API reports it

## Status

accepted

Supersedes, for a context overflow, ADR-0020's rule that the message is
`prompt is too long: ` followed by the backend's own message and nothing else,
and its rule that response headers stay relayed as the backend sent them, which
this ADR keeps for every header but `x-should-retry`. Supersedes, for a context
overflow, the rule that a backend's 4xx or 5xx keeps its status (ADR-0005's
upstream errors, ADR-0010's errors). The rest of all three stands.

## Context

ADR-0020 has the router report a backend's context overflow as
`prompt is too long: ` followed by the backend's own words, with the backend's
status and headers. Claude Code compacts on that wording, but how fast it
recovers depends on what else the response carries. Measured on Claude Code
2.1.341:

- An HTTP 400 whose message reads `prompt is too long: N tokens > M maximum`
  makes the client size its summary request to `M` at once. Without parseable
  numbers it shrinks the request step by step, and each refused step is sent
  twice. The client reads the numbers only when nothing but non-digits stands
  between `prompt is too long` and `N`.
- An HTTP 400 whose message reads ``input length and `max_tokens` exceed
  context limit: A + B > C`` makes the client send the request again with
  `max_tokens` lowered to `C - A - 1000`, without compacting. It compacts when
  less than 3000 would remain.
- The same overflow on HTTP 500 is retried 11 times over 171 seconds before
  the client compacts. A 400 that carries `x-should-retry: true` is retried with
  backoff (8 sends in 75 seconds). A 500 that carries `x-should-retry: false` is
  compacted at once.

The backends' own words often hold these numbers. vLLM writes the window, the
prompt and the requested output into its messages, in either wire format.
llama.cpp, and LM Studio which relays it, write the prompt and the window.
Nothing fixes the status an overflow arrives with: the codecs recognise one
whatever the status (ADR-0020), and on a 5xx the client's retries come first.

## Decision

- The IR's context-overflow failure carries the sizes the backend's words give,
  as one of three shapes: the prompt alone is over the window (prompt and
  window), the prompt fits and the requested output does not (prompt, output
  and window), or no sizes that show either (the window when the words name
  it). A prompt that fills the window exactly is over it. Both codecs read the
  sizes from one table of server wordings in `ir/`, beside the table that
  recognises an overflow.
- The Anthropic codec chooses the wording from that data alone:
  `prompt is too long: N tokens > M maximum (<backend's words>)`,
  ``input length and `max_tokens` exceed context limit: A + B > C (<backend's
  words>)``, or, without sizes, `prompt is too long: <backend's words>` as
  before. The backend's words follow the numbers in parentheses, so no digit of
  theirs stands between the phrase and `N`.
- An Anthropic error document from a `kind = "anthropic"` backend that its
  codec reads as an overflow has its `error.message` reworded that way, and
  nothing else changes, its `content-type` included. The codec reads
  `error.type` as well as the message, so a document whose type names an
  overflow is reworded even when its message does not say so. A message that
  already starts with either wording goes out as it came.
- Every response the router classifies as a context overflow, while it still
  chooses the status, goes out as HTTP 400 with `x-should-retry: false`,
  whatever status and `x-should-retry` the backend sent. That covers an `openai`
  backend's error response, an `anthropic` backend's error response, and an
  `openai` backend's 2xx error document, which the router reads whole before it
  answers, whether the request streamed or not. Every other response header is
  relayed as before.
- An overflow that an `openai` backend reports inside an event stream is an
  `error` event with the same message. Its status stays 200: the headers went
  out before the first event (ADR-0014). An `anthropic` backend's event stream
  is relayed as it came.
- A `passthrough` backend's response keeps its bytes, status and headers. An
  `anthropic` backend's error body that its codec reads as an overflow but that
  is not an Anthropic error document keeps its bytes and `content-type`, and
  still goes out as HTTP 400 with `x-should-retry: false`.

## Consequences

- When the backend names its numbers, Claude Code compacts to the backend's
  window with one summary request, or lowers `max_tokens` without compacting
  when only the output was over.
- An overflow that arrives on a 5xx no longer waits out the client's retries.
- The message is not the Anthropic API's byte for byte: the backend's words
  follow the numbers.
- A wording the table cannot size gets the unsized message, as before.
  Supporting a new wording is one table row. A row that names the wrong role
  states a wrong number to the client, so each server's wording has a test.
- The console reports the status the client received. The body log keeps the
  backend's status.
- An error event inside a stream still costs Claude Code one more request
  without streaming, which then gets the 400.
