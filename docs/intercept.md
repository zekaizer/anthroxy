# Intercepting Claude Code and the desktop app

Some Claude Code sessions cannot be pointed at the router with
`ANTHROPIC_BASE_URL`: the desktop app starts its SSH Code sessions with that
variable set to Anthropic and ignores what settings say. Such a session still
honours an HTTPS proxy. With `[intercept]` the router is that proxy: the
subscription keeps going to Anthropic as before, and a request for a
`[[models]]` model takes its route instead. The decision and its limits are in
ADR-0023.

## Setting it up

The console's Intercept tab walks through the same steps with the values to
copy, marking each one done once the listener has seen it happen.

On the machine Claude Code runs on (for a desktop SSH session, the remote
machine):

```toml
[intercept]
listen = "127.0.0.1:8788"                # the default; see below for a LAN address
# ca_dir = "~/.config/anthroxy/intercept" # the default
```

```sh
anthroxy intercept init                  # ca.pem, and ca.key owner-only, in ca_dir
systemctl --user restart anthroxy        # the listener is bound at start
anthroxy env --intercept --format json   # the settings: proxy, CA, model windows
```

Merge the printed object into `~/.claude/settings.json`, or into a folder's
`.claude/settings.local.json` for that folder only. Claude Code refuses the two
variables under `env`, `HTTPS_PROXY` and `NODE_EXTRA_CA_CERTS`, from settings
committed to a repository. Sessions started afterwards go through the router.
To try it without touching settings, `anthroxy claude --intercept [claude
arguments]` starts one session with the same settings, after checking that the
listener answers and the CA exists; it leaves out the gateway variables a shell
may have kept from `anthroxy env`, which would take the session off the
subscription.

`modelSettings` is there when a model declares a `context_window` of at least
100000 ([Configuration](configuration.md#models)). Without its entry Claude Code
takes a local model for a 1M one, and compacts only after the backend has
refused the conversation. Only the ids it names are affected.

The router reads `ca.key` at start and fails to start without it. It installs
nothing in any trust store: Claude Code trusts the CA through
`NODE_EXTRA_CA_CERTS` alone, and only the desktop app needs it
[in the machine's store](#the-desktop-app). The CA's name constraints permit
`api.anthropic.com` and `claude.ai` only, so it cannot vouch for another host
even where it is trusted.

## What happens to a connection

| `CONNECT` to | Inside it | Result |
| --- | --- | --- |
| `api.anthropic.com:443` | `POST /v1/messages`, or any path under it, naming a `[[models]]` id or alias | Routed like any request to the main listener: backend credential, translation, `emulate`, statistics, the console. |
| | `GET /api/claude_cli/bootstrap` | Relayed, then `[[models]]` appended to `additional_model_options`. |
| | anything else | Relayed to Anthropic unchanged, the client's credential included. |
| `claude.ai:443` | `GET /edge-api/bootstrap/<org>/app_start` | Relayed, then `[[models]]` appended to the desktop picker's Code lists. |
| | anything else | Relayed unchanged. |
| any other host | — | A byte tunnel; the router does not read it. |

- `routing.default_model` and live catalogues do not apply here: they would
  take Anthropic's own models. An alias that equals an Anthropic model id does,
  and takes that model away from the subscription.
- The two lists are rewritten only when the answer is a 200 JSON object of the
  shape expected; anything else passes through. An id already listed is not
  added twice. Each row shows `display_name` (the id without one) and
  `<backend> via anthroxy`.
- Relayed requests are not in the statistics or the console. Errors the router
  produces itself are Anthropic error documents: 502 when the host cannot be
  reached or a request asks for a protocol upgrade.
- Leaves are issued in memory for 30 days and replaced before they end.
- A plain-HTTP request in absolute form (`GET http://host/path`, what a
  program sends with `HTTP_PROXY` set) is forwarded to its host unread: the
  request line in origin form, `Host` set to the URL's host, the proxy's
  hop-by-hop headers removed and `Connection: close`, so each request takes
  its own connection. A request head over 8 KiB is answered 431, anything
  else 405.
- A session on a local model still sends Anthropic two things, measured with
  desktop app 18.35363.2 and Claude Code 2.1.335: after each turn the tail of
  the conversation to `claude-haiku-5-5` (a `/v1/messages` request of class
  `auxiliary` that judges whether the agent is done), relayed on the
  subscription; and, from the desktop app, the first message to
  `claude.ai/api/organizations/<org>/dust/generate_title_and_branch` for the
  session title. A turn's main request, and the auxiliary requests that name
  the session's model, go to the backend.
- Claude Code threads its requests to `api.anthropic.com`
  ([Message threads](claude-code.md#message-threads)). A routed request that
  belongs to a thread is refused with a code the client acts on
  ([HTTP API](http-api.md)): it sends a local model the whole conversation from
  then on, for one refused request per model per session. Anthropic's own
  models keep their threads.

## Choosing a local model

- In any session: `/model <id>`. Claude Code first sends the id a one-token
  request, which the backend answers, then uses it. Typed into the desktop
  app's composer it starts the session on that id, shown as an unsupported
  model, with no picker row needed.
- In Claude Code's own picker: the rows from the bootstrap answer, from the
  session after the one that fetched it (the list is cached).
- In the desktop app's picker: rows appear only when the desktop app's own
  traffic goes through the listener and its machine trusts `ca.pem`, which the
  next section sets up. A selected row is remembered; with the rows gone the
  picker falls back to an Anthropic model.

## The desktop app

The app needs three things on the machine it runs on: `egressProxyUrl`, its own
proxy setting, at the listener; `ca.pem` in the machine's trust store; and the
models' windows in `~/.claude/settings.json` there. The app starts the Claude
Code sessions on that machine with `HTTPS_PROXY` and `HTTP_PROXY` both set to
its proxy and `NODE_USE_SYSTEM_CA=1`, so they go through the listener too.
Commands such a session runs inherit `HTTP_PROXY`; their plain HTTP is forwarded
as above. A session over SSH or inside WSL gets neither the proxy nor the CA: a
model of the router is then one it cannot use. There, the settings from
`anthroxy env --intercept --format json` belong in `~/.claude/settings.json`.

### Windows

One script does all three, for the Windows host of a router in WSL2 as for any
other machine that reaches the listener. Windows reaches a listener on
`127.0.0.1` inside WSL2 at the same address, so `listen` can stay as it is.
Download it from the console's Intercept tab, or print it:

```sh
anthroxy intercept desktop-script > /mnt/c/Users/<you>/Downloads/anthroxy-desktop.ps1
```

Then, in a PowerShell window of the app's user, not one opened as administrator:

```powershell
powershell -ExecutionPolicy Bypass -File "$HOME\Downloads\anthroxy-desktop.ps1"
powershell -ExecutionPolicy Bypass -File "$HOME\Downloads\anthroxy-desktop.ps1" -Undo
```

Quit the app from its tray icon and open it again after either: it reads the
setting once, at start. The script holds the listener's address, the CA
certificate (never its key) and the model windows as they were when it was
rendered. After a change to `[[models]]`, run a new one.

| It sets | Where | `-Undo` |
| --- | --- | --- |
| The CA | `LocalMachine\Root` | removes that certificate |
| `egressProxyUrl`, and `disableWslSessions` = `false` | `HKLM\SOFTWARE\Policies\Claude` | removes both if the proxy is still this listener |
| `modelSettings.<model>.autoCompactWindow` | `%USERPROFILE%\.claude\settings.json` | removes the entries that still hold the router's value |

- It changes nothing and says why when that policy key holds anything else,
  which is an administrator's, or when nothing accepts a connection at the proxy
  address, because the app does not fall back to a direct connection (measured
  on Windows 11 with desktop app 20.3155.1). The same goes for a router that
  stops later: start it, or run `-Undo`.
- Windows asks for administrator rights once, for the first two rows, which
  apply to every account of the machine. The administrator may be another
  account than the app's user.
- In `settings.json` every other value stays. The previous file is kept beside
  it as `settings.json.anthroxy-<time>.bak`. A file that is not JSON, or has
  comments, is left alone with a message.
- Running it again is safe: what is in place is not touched.

`desktop-script --host H` names the listener for a desktop app on another
machine, as `env --host` does for the main listener. The listener must then be
on an address that machine reaches; it has no authentication, so name the peers
it serves, for example `allow = ["192.168.1.0/24"]`. A listener on loopback is
reached through a tunnel instead, for example
`ssh -N -L 8788:127.0.0.1:8788 dev`, with the script as it is.

The policy is the machine's, not the user's, because of Code sessions inside
WSL. Any policy makes the app take the machine for a managed one and refuse
them, and it takes `disableWslSessions` = `false` from `HKLM` only. A value
there makes it ignore the whole `HKCU` key, so the proxy has to stand beside it.
Both were seen with the same app: refused with `egressProxyUrl` in `HKCU` alone,
allowed, with network for its shell commands, with the two values in `HKLM`.
What else a policy changes is in
[Deploy with MDM](https://claude.com/docs/third-party/claude-desktop/mdm).

Without `egressProxyUrl` the app follows the system proxy, which would be
`https=<host>:8788`. Every program that follows it then sends its HTTPS through
the router as well, tunnelled untouched except for the two hosts. Without the
scheme their plain HTTP goes there too.

### macOS

From Anthropic's documentation, not tried:

- `egressProxyUrl` is the same key in a configuration profile, in a payload for
  `com.anthropic.claudefordesktop`
  ([Network proxy](https://claude.com/docs/third-party/claude-desktop/network-proxy),
  [Deploy with MDM](https://claude.com/docs/third-party/claude-desktop/mdm)):

  ```xml
  <key>egressProxyUrl</key>
  <string>http://127.0.0.1:8788</string>
  ```

- `ca.pem` has to be trusted in the System keychain.
- Quit the app and open it again.

The model windows go into `~/.claude/settings.json` on the Mac: the
`modelSettings` object that `anthroxy env --intercept --format json` prints,
alone.

## The kill switch

The console's Intercept tab shows the switch and turns it off and on, and
shows what the listener saw since the router started; see
[the console](console.md).

```sh
anthroxy intercept off      # every host tunnelled, within a second
anthroxy intercept on       # terminated again
anthroxy intercept status   # listener, CA, switch
```

`off` creates a `tunnel` file in `ca_dir`; no restart and no change to Claude
Code's settings. Every `CONNECT` checks it, and every connection already
terminated checks it each second and closes after the response in flight, so
the client's next request opens a tunnel.

A client that aborts the handshake with a TLS alert, for example because it
stopped trusting the CA, switches its host to a tunnel on its own, with a
`WARN` saying so (ADR-0028). That holds for its address only, until the router
restarts or the console's button undoes it. It does not happen once a program
at that address has sent a request for that host through the listener: a script
that does not know the CA fails by itself and the sessions beside it stay
intercepted. `anthroxy intercept status` reads the switch file and does not
show such a tunnel; the console does.

The switch covers a fault inside the router, not a router that is down: with
`HTTPS_PROXY` set and nothing listening, Claude Code cannot reach Anthropic.
Keep the router running as a service, or remove the two variables.

Commands Claude Code runs inherit `HTTPS_PROXY`. They are tunnelled untouched,
except a request to one of the two hosts from a program that does not read
`NODE_EXTRA_CA_CERTS`, which fails certificate verification.
