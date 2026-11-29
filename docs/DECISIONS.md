# Decisions

The design decisions every change in this repository follows. Each one states the design as it is; a change that
breaks one changes this file in the same commit. The commands and rules for working in the repository are in
[AGENTS.md](../AGENTS.md), and the usage guide is [docs/USAGE.md](USAGE.md).

## D1: One binary, one workspace

The tree is the Rust workspace under `crates/`, and every part ships as the one `huddle` binary. The huddle
plugin (`plugin/`) and the five provider plugins (`plugins/`) live in this repository. huddle is the only
repository maintained.

## D2: One router per user

huddle-router is its own process, `huddle router serve`, and nothing else serves model traffic
([ADR-4](adr/0004-router-process.md)). It listens on `127.0.0.1:4835`; `HUDDLE_ROUTER_PORT` moves it, and the
port rule accepts plain digits only. Its health answer is `GET /huddle-router/health`. A second start finds the
first through the lock, names the holder and exits 0; a stale lock never blocks a start.

## D3: Providers are data

The five providers live once, compiled in (`crates/huddle-catalog`). A provider is enabled when its setup
recorded it in `~/.config/huddle/providers.toml`, which the daemon re-reads on change: a lane appears
within one poll. A request's `model` is matched against every enabled provider — catalog ids first, then the
longest model prefix, case-sensitively. A model no lane claims goes to Anthropic.

## D4: State

Files live in the XDG folders, split by kind. Config (`~/.config/huddle/`) holds `config.toml`, `providers.toml` and
`harnesses.toml`. Data (`~/.local/share/huddle/`) holds `bin/` and the CA in `ca/`. State (`~/.local/state/huddle/`)
holds `huddle.db`, the log, `run/` (the lock, `router.toml`, the handover socket), the settings ledger and the jobs.
`HUDDLE_CONFIG_HOME`, `HUDDLE_DATA_HOME` and `HUDDLE_STATE_HOME` point at huddle's own folder for a kind; else
`XDG_<KIND>_HOME/huddle`; else the default. Huddle's files are TOML, and every state file is written through an
atomic rename into a private directory. Nothing is written under `~/.agents`.

## D5: A provider's key

A key is read from the provider's environment variable first, then the OS keystore, then its mode-600 key file at `~/.config/huddle/keys/<p>`.
The lookup is cached, shared between concurrent requests and cleared on refusal. A key of the wrong shape is
refused without its value ever appearing in an error, a log line or a debug print.

## D6: Claude Code settings

Setup patches `~/.claude/settings.json` in place: the proxy pointing at the router, the CA root in
`NODE_EXTRA_CA_CERTS`, loopback in `NO_PROXY`, and the provider's models in the model picker. The first patch
keeps a private backup and a ledger of what huddle wrote. A proxy or CA of the user's own is never touched, a
foreign proxy switches that provider to its base URL, and undo restores the original bytes while keeping every
edit the user made in between.

## D7: Two hook events

The plugin wires two events and no more: SessionStart re-applies each enabled provider's wiring, names each
provider whose key is missing and brings a stopped router back; a
UserPromptSubmit probe checks the router within its one-second budget and brings a dead one back without
waiting. A hook exits 0 on any failure, stays silent when it has nothing to say, and every hook word a binary
has dropped stays a silent exit 0.

## D8: Hooks run the stable binary

Every hook line runs `${HUDDLE_DATA_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/huddle}/bin/huddle` when it is there, and the bootstrap
only until the first binary exists, so a session's hooks outlive a plugin update
([ADR-1](adr/0001-hooks-run-the-stable-binary.md)).

## D9: Never a chain

The daemon never sends upstream traffic through another router. It recognises one by the canonical address, its
own port, and by asking a loopback proxy for a router health answer — never by a port list alone — drops it and
goes direct. A proxy that is no router is kept and honoured, CONNECT tunnel and credentials included.

## D10: Never cut claude off

The router runs in its own process (D2) and every expected failure is a value. A binary update takes the
listening socket over through the handover socket without the port closing, and the old daemon drains within its
budget: idle connections and feeds close at once, a request in flight finishes, a tunnel quiet for 3 s closes. A router whose resident size passes the ceiling (1 GiB by default,
`HUDDLE_ROUTER_RSS_CEILING_MB`, checked every 30 s) hands itself over the same way.

## D11: A streamed request is sent once

A request body streams from the client to the upstream. The router keeps the first 1 MiB (the replay prefix) so
it can send the request again, reads at most 256 KiB ahead of what the upstream has taken (the window), and drops
every chunk past the prefix once it is sent. A body holds at most replay prefix + window + one frame in memory:
1 MiB + 256 KiB + up to 64 KiB, never the whole upload.

An upstream reset on a reused socket before the body reached the transport retries once, on a fresh connection,
replaying the body from byte zero, while the whole body is still held. Once a chunk past the prefix is sent, the
body cannot be replayed, so the client gets the cut and retries. When the client stops while a retry is relaying
its body, the upstream sees a second request that is length-framed and incomplete, so it cannot be processed:
an upstream never receives a second request it could process. A timeout or a refused connection is never
retried, and an answer already streaming is never sent again in full.

## D12: Request history

Every finished request is one row in `huddle.db` under the state folder: time, session, project, agent, model, lane,
status, reason, tokens and cache, time to first token, duration, stop reason, upstream id, whether it streamed,
router time in microseconds, connection kind (`conn`: 0 fresh, 1 reused; the connection that carried the answer), dial
time (`dial_ms`: DNS, connect and TLS together, empty on a reused socket), request and answer bytes, attempts, and a
capture id (an integer the router gives the request while capture is on, empty otherwise; the daemon's boot number
is its high half, so two starts never share one), and one-hour cache writes (`cache_write_1h`: the part of the cache
writes the answer says is kept for an hour, empty when it gives no split).
With capture on, the row of a captured request also keeps twelve shape numbers, all integers and empty otherwise: `msgs`,
`tools`, `tool_uses`, `tool_results`, `system_bytes`, `last_user_bytes`, `images`, `docs`, `max_tokens`, `thinking`,
`thinking_budget` and `answer_tool_calls`. The recorder counts them from the request body and the answer and writes them
to the row, retrying every 2 s for 60 s while the row is not yet in the file.
`huddle.db` holds no prompt, key or header value, and `text.db` is
where text lives: with capture on (`[capture] enabled`, off by default) the file `text/text.db` under the state
folder (mode 0600, in its own 0700 folder) holds each captured request's system prompt, tools, messages and
answer. Each distinct message is stored once, keyed by a SHA-256 hash with `cache_control` marks left out, and
linked to the row by its capture id. Header values never reach `text.db`. Before a text is stored, each key the
router holds and every run that starts with one of the blanked prefixes (`sk-ant-`, `sk-`, `sk_live_`, `ghp_`,
`gho_`, `ghu_`, `ghs_`, `ghr_`, `github_pat_`, `glpat-`, `glrt-`, `xapp-`, `xoxa-`, `xoxb-`, `xoxp-`, `xoxr-`,
`xoxe-`, `xoxs-`, `AKIA`, `ASIA`, `AIza`, `rk_live_`, `npm_`; a run of at least 8 letters, digits, dots, underscores or
dashes follows each prefix, `npm_` asks 30 letters or digits), a `Bearer <token>` or `bearer <token>` run, a JWT or a
private key block is replaced by `[redacted]`; a key in a shape not on the list is stored as written. In a URL, the
password of `scheme://user:password@host` and the whole user of `scheme://token@host` are replaced too. The blanking is
a seatbelt, not a wall, which cannot catch a password outside a URL with no prefix, personal data, a secret split by
JSON escapes, or a secret split across two content blocks. A streamed answer is stored as readable text, not as raw
frames: its deltas are joined per content block
(`text`, `thinking`, `tool_use <tool name>`, then `stop: <reason>`) before it is blanked, so a secret the model
sends in pieces is blanked whole; a frame that does not parse is left out and the text is marked incomplete. It is
kept `[capture] keep_days` (7) or `[capture] max_mb` (2048), whichever bites first.
A writer thread batches the inserts off the request path, and rows older than `[history] keep_days` in `config.toml`
(90 by default) are pruned once a day. Rows without usage are filled from Claude Code's session logs when a page is
open and when a history query runs. `huddle provider <p> usage` and the dashboard's history views read the database.
Claude models are priced at API list rates and labelled API-equivalent.

Stored text parts of 256 bytes or more are zlib-compressed (level 6) in `text.db`, hashed on their plain bytes, so equal text still dedups. `flate2` is a runtime dependency of `huddle-router` for it; `huddle-history` stays free of it.

The router asks providers for quota or balance only while a dashboard is open: each set-up provider at most every 5
minutes, with its own key sent only to its own API host, and the last answer is cached with its time.

## D13: Delegation through jobs

`huddle run <harness> <task>` starts a job: the caller's folder (or the one `--dir` names), a driver running the named
harness, and the checks the caller gated it with. The report comes back verbatim — a verdict is what huddle
measured, and the harness decides what to do with it. `accept` lands the commit, `result` shows the report,
`cancel` stops the job and leaves the folder as it is, and a killed driver's process group is reaped by the next word.

## D14: Tests are hermetic

Every test runs on the kit's temp home (`crates/huddle-testkit`), which gives `HOME`,
`CLAUDE_CONFIG_DIR` and every `XDG_*` variable a private directory, leases its ports and lets no owner
variable reach a child. Upstreams and harnesses are in-process fakes. A run that leaves a process or a temp
entry behind fails, and no test reaches the live router's port or writes the process environment.

## D15: The router supervises itself

`router serve` is a parent that takes the lock, binds (or takes over) the port, and runs `router serve --worker`
with the listening socket on fd 3. The parent serves nothing: it owns the lock, the record and the handover socket,
and restarts a worker that exits for any reason but a stop, at once the first time, then 1 s, 2 s, 5 s and 30 s
apart after fast crashes (a worker that lived 10 s starts the delays over). The socket never closes while the parent
lives, so a dial during a restart waits in the kernel queue. A handover gives the socket to the taker, then tells the
worker (SIGUSR1) to stop accepting and drain; a stop sends it SIGTERM. A worker whose parent died stops itself. No
OS service is involved; the session hooks stay as the backup.

## D16: MCP over HTTP stays on the loopback

The router serves the MCP tools at `/mcp` on its own port, answering only `127.0.0.1:<port>` and `localhost:<port>` as Host and the `http` origins of those two, never a dashboard host, and no standalone event stream (a GET is refused). The release binary grew from 7,320,720 to 8,578,240 B on macOS with the HTTP service, and Linux builds run about 1.5 MB larger, so the size limit moved from 10 MB to 12 MB.

The loopback alone lets any local process call every tool, `huddle_run` included, so `/mcp` also needs a token: 32 random bytes from `/dev/urandom` as hex in `mcp-token` in the state folder, mode 0600. The router checks Host and Origin first, then compares `Authorization: Bearer <token>` in constant time, and answers a missing or wrong token with the same 401 and one JSON-RPC error. It reads the file on each request, so setup, uninstall or a replaced file never leave it holding an old token. Claude Code gets the header from the plugin's `headersHelper` (`huddle mcp headers`), which runs for a plugin's server with no trust prompt; the token never goes in `settings.json`, a URL or a log. OAuth discovery paths (`/.well-known/`) are answered on the loopback with a 404, so the probe a client sends after a 401 is never forwarded upstream.

## D17: The plugin declares one MCP server, over HTTP

`plugin/.mcp.json` declares `huddle`, the router's `http://127.0.0.1:4835/mcp`. A stdio server would start one `huddle mcp` process per Claude session (about 4 MB each, idle) and put a second copy of the 11 tool schemas in the model's context, so the plugin ships none. `huddle mcp` stays in the binary for clients that start a process, and an e2e calls every tool on both transports and requires the same answers.

- The tools need the router up: it is the one process that already holds the history and the quota.
- The server is named `huddle`, so tool names read `mcp__plugin_huddle_huddle__huddle_run`.
- The `headersHelper` finds the binary the way the session hook does: `HUDDLE_DATA_HOME`, else `XDG_DATA_HOME/huddle`, else `~/.local/share/huddle`. It reads the variables inside `sh`, because Claude Code expands `${...}` in the file before the shell sees it.

## D18: HTTP/2 to the API host only

The router offers `h2` by ALPN to the Anthropic host alone, and only when `[router] http2` is on (the default). One HTTP/2 connection carries every session's requests as streams, so a burst neither dials once per request nor meets a stale pooled socket. A cold burst dials once: the first request leads the dial and the rest wait for it, then ride its connection; a host that answers with HTTP/1.1 is remembered and dials side by side as before.

- Provider lanes stay on HTTP/1.1: their hosts are many, their traffic is small, and each has its own failure rules.
- A WebSocket upgrade cannot ride HTTP/2, so it dials HTTP/1.1 in a pool of its own.
- One stream's failure never ends the shared connection; a connection that is no longer ready leaves the pool and the next request dials a new one.
- A request body that stops short (a cancelled or stalled upload) ends its stream with a reset, never with `END_STREAM`, so the API host never takes a cut body for a whole one.
- The pre-dial when a decrypted tunnel opens leads the host's dial too: the requests that arrive meanwhile ride its connection.

### HTTP/2 to Anthropic: measured

`router_overhead` (release build, `cargo test --release -p huddle --test router_overhead`) holds its limits with HTTP/2 on: 5 ms added first byte and 1 ms per chunk. Each cell is the median of three runs on a quiet machine (load 10 to 20 at each start), in ms, before and after interleaved. "Before" is `f09a6f87`, the commit before the HTTP/2 client; "after" is `58d599a0`, the HTTP/2 client with its error handling.

| Added first byte (ms) | before lane | after lane | before CONNECT | after CONNECT |
|---|---|---|---|---|
| 0 B | 0.06 | 0.07 | 0.06 | 0.06 |
| 100 KiB | 0.17 | 0.20 | 0.03 | 0.06 |
| 2 MiB | 0.65 | 0.79 | -0.71 | -1.13 |

| Added per chunk (ms) | before lane | after lane | before CONNECT | after CONNECT |
|---|---|---|---|---|
| 0 B | 0.022 | 0.021 | 0.024 | 0.026 |
| 100 KiB | 0.020 | 0.020 | 0.021 | 0.023 |
| 2 MiB | 0.023 | 0.019 | 0.024 | 0.022 |

- No cell rises more than 0.14 ms for first byte or 0.002 ms for a chunk. A machine running many other jobs moved the same cells by up to 0.5 ms between runs, so a comparison needs a quiet one.
- Allocations per request and per answer frame, from `x7_request_budget`, are the same on both sides: 127 to 129 per request, 0 per frame, 3 live tasks per held request. That test's upstream speaks plain HTTP/1.1, so it shows that negotiation adds no allocation to the HTTP/1.1 path; it does not run HTTP/2.
- The reference upstream is a plain TLS server without `h2`, so the client falls back to HTTP/1.1 on it. The numbers show that offering `h2` and keeping the shared pool add no time on that path.
- Loopback has no round trip, so it cannot show what HTTP/2 saves on a real network: one handshake instead of one per burst.
- Real traffic settles it: the `conn` and `dial_ms` of each history row. The fresh share of Anthropic requests should fall, and the first-byte time of fresh requests should sit above that of reused ones by about one dial.
