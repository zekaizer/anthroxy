# 0023. Intercepting proxy for Claude Code and the desktop app

## Status

accepted; which `/v1/messages` paths take a route extended by ADR-0027; what a
refused certificate turns off superseded by ADR-0028

Extends ADR-0003 and ADR-0016: a request can reach a route through Claude
Code's HTTPS proxy as well as through `ANTHROPIC_BASE_URL`.

## Context

The operator wants a subscription login and local models in the same Claude
Code session. ADR-0016 serves that when Claude Code is started from a shell:
`ANTHROPIC_BASE_URL` points at the router, the subscription bearer passes
through to Anthropic, and `[[models]]` routes the rest.

Most sessions are not started from a shell. The Claude desktop app opens a
Code tab session on a remote machine over SSH, deploys its own CLI there, and
starts it with `ANTHROPIC_BASE_URL=https://api.anthropic.com` and a
host-supplied OAuth token. Measured on desktop CLI builds 2.1.330 to 2.1.335
and desktop app 18.19841.1 (2026-12-07):

- Settings cannot move that address. The CLI states that a session whose
  provider is managed by the host ignores settings-sourced provider and auth
  configuration, and an `ANTHROPIC_BASE_URL` in settings had no effect.
- The same session honours `HTTPS_PROXY` and `NODE_EXTRA_CA_CERTS` from the
  user's `~/.claude/settings.json` or a folder's `.claude/settings.local.json`,
  and trusts that extra CA for `api.anthropic.com`. By the CLI's own message,
  only settings committed to a repository are refused for this.
- Through such a proxy the session sends the subscription OAuth bearer to
  `api.anthropic.com` for `/v1/messages`, `/api/oauth/*`,
  `/api/claude_cli/bootstrap`, `/api/event_logging/*`,
  `/api/organizations/<org>/model_selector/<surface>`
  and others. Other hosts (telemetry) are reached with
  `CONNECT` too.
- `/model <id>` typed in the session accepts an id the app does not list. The
  CLI first sends that id a non-streaming request with `max_tokens: 1`; when it
  gets a valid Messages response, the session's next turns name the id. A
  response it cannot parse leaves the old model in place.
- `additional_model_options` in the bootstrap response is shown in the CLI's
  own picker and in the SDK's model list, from the next session on (the list
  is answered from cache first). The desktop app's picker shows neither
  it nor rows added to the served model catalogue; it lists its own models and
  names a selected unknown id "unsupported model". `modelPicker` and
  `ANTHROPIC_CUSTOM_MODEL_OPTION` in the remote machine's user settings do
  not reach it either.
- The desktop app builds that picker from `model_selector_config` in its own
  `GET https://claude.ai/edge-api/bootstrap/<org>/app_start`, one list per
  surface (`ccd` for the Code tab). The answer carries no signature. With the
  app's traffic sent through a proxy it trusts, a row appended to the `ccd`
  list appeared in the picker under its own name, and choosing it sent that id
  to the remote session, which routed it.
- A session the desktop app starts on its own machine gets both `HTTPS_PROXY`
  and `HTTP_PROXY` set to the system proxy's address, whatever scheme that
  setting names. Its commands then send plain-HTTP requests to the listener
  in absolute form (`GET http://host/path`).

The desktop app's own gateway mode (third-party inference) was measured as
well. Its picker does show a gateway's `GET /v1/models`, but its credential is
a static key, a helper script or an identity provider: the subscription is not
used, and SSH environments are disabled. It does not meet the requirement.

Routing at the DNS level (resolving `api.anthropic.com` to the router) would
need root on the machine, would intercept every program on it, and would still
need a CA the CLI trusts. Changing the deployed CLI is not possible: the app
replaces it on update.

## Decision

- An optional `[intercept]` table adds a second listener beside the existing
  one. It accepts HTTP `CONNECT`, and a plain-HTTP request in absolute form,
  which it forwards to its host unread: the request line in origin form,
  `Host` from the URL, the proxy's hop-by-hop headers removed,
  `Connection: close` so the next request opens its own connection, then
  both directions copied as bytes. Anything else is answered 405. It has no
  client authentication: Claude Code's proxy variables and the desktop app's
  system proxy carry none it could check. Its address defaults to loopback
  and may be any other, so that a desktop app on the same LAN reaches it
  directly; who can reach that address is the operator's choice, unlike
  `v1_auth = "none"` (ADR-0016), which stays loopback-only. `intercept.allow`
  narrows it to a list of address ranges in CIDR form: a connection from
  outside them is answered 403 and closed before its request is read.
  Loopback peers are always allowed, and with no list every peer is.
- Two hosts are intercepted: `api.anthropic.com`, which Claude Code calls, and
  `claude.ai`, which the desktop app calls. A `CONNECT` to either on port 443
  is terminated by the router with a leaf certificate for that name. Every
  other target is a byte tunnel the router does not read.
- Leaves are issued in memory by a CA kept in `intercept.ca_dir`: a key written
  owner-only (`private_fs`) and a certificate whose name constraints permit
  those two names only, so the key cannot vouch for any other host. The CA is
  created by `anthroxy intercept init`, never as a side effect of `serve`; a
  configuration with `[intercept]` and no CA fails at start. The router
  installs nothing in a trust store. Claude Code trusts the CA through
  `NODE_EXTRA_CA_CERTS`; a desktop app trusts it only if the operator adds it
  to that machine's store.
- Inside a terminated connection the router speaks HTTP/1.1 (ALPN offers
  nothing else) and handles each request on its own:
  - `POST /v1/messages` and `/v1/messages/count_tokens` to `api.anthropic.com`
    whose `model` is a `[[models]]` id or alias take the existing route to
    that backend, with everything ADR-0003 and later give a route: credential,
    translation, `emulate`, errors, statistics. Only that lookup applies:
    `routing.default_model` and live catalogues would capture Anthropic's own
    ids. The `/model` check above is an ordinary non-streaming request and is
    answered as one.
  - `GET /api/claude_cli/bootstrap` on `api.anthropic.com` is forwarded, then
    `[[models]]` are appended to `additional_model_options` (`model`, `name`
    from `display_name`, `description`).
  - `GET /edge-api/bootstrap/<org>/app_start` on `claude.ai` is forwarded, then
    each `[[models]]` entry is appended to the `ccd`, `code` and `cc` lists of
    `model_selector_config` as a copy of that list's first row with `id`,
    `name`, `short_name` and `description` replaced.
  - Both rewrites send the request with `Accept-Encoding: identity` and pass an
    answer that is not a 200 JSON object of the expected shape through
    unchanged. An id a list already holds is not added twice.
  - Every other request is relayed to the same host as it came: the client's
    credential goes upstream, nothing is rewritten, redirects are passed back,
    and egress trust is ADR-0008's. A request asking for a protocol upgrade is
    answered 502 and logged; none was seen from either client.
- `intercept.origins` may point a host at another origin; it exists for tests
  and mirrors, and defaults to the host itself over HTTPS.
- A kill switch turns the listener into a plain tunnel for both hosts without
  any change to the configuration or to Claude Code's settings:
  - by hand: `anthroxy intercept off` creates a `tunnel` file in `ca_dir`,
    `anthroxy intercept on` removes it; every `CONNECT` reads it, and a
    connection already terminated reads it each second and closes after the
    response in flight, since a client keeps its connections open for
    minutes;
  - on its own: when a client aborts the handshake with a TLS alert, for
    instance because it no longer trusts the CA, that host is tunnelled from
    then on until the router restarts, with a warning in the log.
- `anthroxy env --intercept` writes `HTTPS_PROXY` and `NODE_EXTRA_CA_CERTS` in
  each format it already writes, for a user's or a folder's settings.
- TLS termination and certificate issuance use `tokio-rustls` and `rcgen`,
  already in the test suite, promoted to runtime dependencies. Both use the
  `ring` provider the router already links.

## Consequences

- A desktop SSH session keeps its subscription and gains local models:
  through `/model <id>` with nothing else set up, and as named rows of the
  desktop picker when the desktop app's own traffic also goes through the
  router and its machine trusts the CA. In a terminal the CLI's picker lists
  them from the bootstrap answer.
- The design depends on Claude Code and the desktop app trusting an extra CA
  for Anthropic's hosts and on two response shapes, none of which is a
  published contract. Pinning a host would end the mode for it; the automatic
  switch then keeps sessions working as a plain tunnel. A changed response
  shape only removes picker rows, because the merge passes an unrecognised
  answer through.
- The router holds a CA key. Its name constraint and owner-only file limit
  what a leaked key can sign, and only processes given the CA trust it.
- The router itself becomes a dependency of every session pointed at it: the
  kill switch covers a fault inside the router, not a router that is not
  running. The service unit (ADR-0006) keeps it up.
- Forwarded requests are not recorded in the statistics or the console;
  locally routed ones are, like any other exchange.
- Settings `env` reaches the session's tools as well. Commands Claude Code runs
  inherit `HTTPS_PROXY` and are tunnelled untouched, except a request to an
  intercepted host from a program that does not read `NODE_EXTRA_CA_CERTS`,
  which fails certificate verification. Their plain HTTP, sent here when the
  desktop app sets `HTTP_PROXY`, is forwarded the same way.
- CLAUDE.md's ingress constraint widens: ingress is Claude Code, through
  `ANTHROPIC_BASE_URL` or through its HTTPS proxy, and the desktop app's own
  requests to `claude.ai`. The IR rule is unchanged; an intercepted request to
  an `openai` backend crosses the IR like any other.
- On a non-loopback address the listener is an open proxy for everyone who
  can reach it: any host through it, and the `[[models]]` backends on their
  own credentials. Binding it there suits a LAN the operator trusts; a
  desktop app elsewhere reaches a loopback listener through a tunnel.
