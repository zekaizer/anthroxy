# 0026. A model that takes no images refuses them in words the client acts on

## Status

accepted

Supersedes, for a backend's refusal of images, the rules that the backend's
message, status and `x-should-retry` reach the client (ADR-0005, ADR-0010,
ADR-0020). The rest of all three stands.

## Context

Claude Code sends the whole conversation with every request. Once an image is in
it, a model that takes none refuses every later turn, and `/compact` with it,
because the summary request carries the image too. The image comes from the
user, from a file or screenshot a tool returned, or from an earlier turn on
another model, and switching models mid-session is what the router is for.

Claude Code takes the images out and sends the request again when the refusal is
worded in a way it knows. Measured on 2.1.353 and 2.1.357 against a backend that
refuses every request holding an image:

- `<name> does not support image input.`, which 2.1.354 introduced, works only
  when it is the whole message. The client tells the user that the model cannot
  read images, sends that model no image again until the conversation is
  compacted, and sends an image the user attached, or one another model has
  already seen, to a model selected later. The name is not compared with the
  model's. 2.1.353 does not know the sentence.
- `Could not process image` works on both. The client removes the images from
  the conversation for good, and a new image costs a new refusal.
- What vLLM, llama.cpp and LM Studio say works on neither, and neither does the
  first sentence with their words after it. The same refusal on HTTP 500 is
  retried for more than a minute.

`User-Agent` carries the client's version: `claude-cli/2.1.353 (external, cli)`.

The router could instead replace images with a note on their way to the backend.
That works with any client version. It also keeps the user from learning that
the model never saw the image, and has the router edit the conversation where
the client does it itself.

## Decision

- `[[models]].images = false` declares that a model takes no images. The default
  is `true`. The router answers `POST /v1/messages` for such a model itself when
  an image is anywhere in its messages, tool results included, and sends the
  backend nothing.
- An error from an `openai` or `anthropic` backend that its codec reads as a
  refusal of images is answered the same way, whether or not the model declares
  anything. One table of server wordings in `ir/` recognises it, for both
  codecs.
- That answer is HTTP 400 with `x-should-retry: false` and an
  `invalid_request_error` document the router writes. Its message is `<model>
  does not support image input.`, with the model name the client sent, for
  Claude Code 2.1.354 or later, and `Could not process image` for an earlier or
  unknown client. It carries none of the backend's words, since the first
  sentence works only alone. The console and the body log keep them.
- A refusal inside an `openai` backend's event stream stays an `error` event
  with the backend's words. Claude Code sends that request again without
  streaming and gets the answer above.
- A `passthrough` backend's own responses are relayed as they came. The
  declaration applies to its models too.

## Consequences

- A session survives an image on a model that takes none, and `/compact` works.
- A client older than 2.1.354 loses the images: a model selected later does not
  get them back.
- The recovery depends on two sentences Claude Code matches. If a version stops
  matching them, sessions break as they did before, and the sentence has to be
  measured again.
- A server whose wording is not in the table needs the declaration. Supporting
  the wording is one table row.
- The refused request is in the statistics and the console as a failed one.
