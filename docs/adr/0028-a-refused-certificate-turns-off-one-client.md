# 0028. A refused certificate turns interception off for one client only

## Status

accepted

Supersedes ADR-0023's rule that a client which aborts the handshake has its
host tunnelled for every client until the router restarts. The rest of
ADR-0023 stands.

## Context

ADR-0023 tunnels an intercepted host on its own once a client ends the TLS
handshake with an alert, so that a Claude Code that stops trusting the CA keeps
its subscription. The rule took one client's refusal as true of all of them.

It is not. Commands Claude Code runs inherit `HTTPS_PROXY`, and a program among
them may not read `NODE_EXTRA_CA_CERTS`. Measured on 0.15.0: one request from
Python to `api.anthropic.com` through the listener turned interception off for
the host. The next request for a `[[models]]` model, from a client that trusts
the CA, went to Anthropic with its conversation. It would have gone on so until
a restart. On a LAN, one machine without the CA did the same to the others.

Clients differ in how they refuse. Python ends the handshake with an alert.
Node completes the handshake, checks the certificate afterwards, and closes
without a request, so a completed handshake does not show trust. curl sent no
alert either.

## Decision

- What the router learns of the certificate it keeps per intercepted host and
  client address, since the router started. Programs on one machine share an
  address and cannot be told apart.
- A request that arrives inside a terminated connection shows that a program at
  that address trusts the certificate for that host. A completed handshake does
  not count.
- A TLS alert that ends the handshake tunnels the host for that address until
  the router restarts, as before, unless a program there is known to trust the
  certificate. Then nothing changes, and the log says so at `INFO`.
- A request on a connection older than the refusal undoes the tunnel.
- `/api/intercept` lists `switch.refused` as `{"host", "peer"}` pairs in place
  of `switch.refused_hosts`.

## Consequences

- A program that does not trust the CA fails on its own, and sessions beside it
  keep their local models.
- When a session's Claude Code stops trusting the CA while another program at
  the same address still uses it, that session cannot connect until
  `anthroxy intercept off` or a restart. Before, it was tunnelled on its own.
- A program that refuses the certificate before any session at its address has
  sent a request still turns interception off for that address. The console
  shows it and can undo it.
