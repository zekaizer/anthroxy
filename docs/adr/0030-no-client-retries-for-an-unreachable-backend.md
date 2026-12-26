# 0030. Claude Code is told not to retry a backend that cannot be reached

## Status

accepted

## Context

When a backend cannot be connected to, the router retries by its own policy
(ADR-0005) and answers 502 with a message that names the backend and the cause.
Claude Code takes any 502 as temporary and sends the request about 10 more
times with growing waits, showing nothing meanwhile under `claude -p`. Each of
those runs the router's own retries again. Measured on Claude Code 2.1.358:

| The backend | Until the message is shown | With `x-should-retry: false` on the 502 |
| --- | --- | --- |
| refuses the connection | 193 s | 0.9 s, one request |
| never answers the connection attempt | 308 s | 10.1 s, one request |

The 10 s are the router's own `upstream.connect_timeout`.

The usual causes are a server that is not running and a wrong address, which
waiting does not mend. A backend that is restarting is the exception, and
nothing the router sees tells it from the others.

## Decision

- Once the router has given up connecting to the backend of a `[[models]]`
  model, its 502 carries `x-should-retry: false`. The status, the message and
  the router's own retries stay as they are.
- Only a connection that was never established counts: refused, timed out,
  a host name that does not resolve, a failed TLS handshake.
- Every other failure keeps its response without the header: a connection that
  broke after it was made, an elapsed response clock, a credential or
  `header_command` that failed, the 503 of a router that is stopping. A
  backend's own answer is relayed under ADR-0020 as before.
- A `passthrough` backend's 502 and the 502 for a request the intercepting
  listener relays do not carry it either. Those requests are the
  subscription's, and Claude Code's retries for it stay its own.

## Consequences

- The message is shown at once, while the user is still looking.
- A backend that is restarting is no longer waited for. The turn ends, and the
  user sends it again. `upstream.retries` and `upstream.retry_backoff` lengthen
  the router's own wait for a refused connection.
- The effect rests on Claude Code honouring the header on a 502, measured and
  not documented. If a version stops doing so, the long wait returns and
  nothing else breaks.
