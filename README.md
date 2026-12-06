<p align="center">
  <img src="assets/banner.svg" alt="huddle — one local router and delegation for Claude Code" width="100%"/>
</p>

<p align="center">
  <a href="https://www.gnu.org/licenses/gpl-3.0"><img src="https://img.shields.io/badge/License-GPL--3.0--or--later-blue.svg" alt="License: GPL-3.0-or-later"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-1.100.1-B7410E?logo=rust" alt="Rust Version"></a>
  <a href="https://code.claude.com/docs/en/plugins"><img src="https://img.shields.io/badge/Claude_Code-plugin-cba6f7" alt="Claude Code plugin"></a>
  <a href="https://github.com/MuhmdRaouf/huddle/actions/workflows/ci.yml"><img src="https://github.com/MuhmdRaouf/huddle/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
</p>

<p align="center">Built with ❤️ for the Claude Code community.</p>

<p align="center">
  <a href="https://github.com/sponsors/MuhmdRaouf"><img src="https://img.shields.io/badge/Sponsor_on_GitHub-EA4AAA?style=for-the-badge&logo=githubsponsors&logoColor=white" height="36" alt="Sponsor on GitHub"></a>&nbsp;&nbsp;<a href="https://buymeacoffee.com/muhmdraouf"><img src="https://img.shields.io/badge/Buy_me_a_coffee-FFDD00?style=for-the-badge&logo=buymeacoffee&logoColor=black" height="36" alt="Buy me a coffee"></a>
</p>

Claude Code sends every model request to Anthropic. A model from Z.ai, Moonshot,
DeepSeek, MiniMax or Alibaba needs its own endpoint and its own key. A task for
another coding CLI needs its own terminal, and its result has to come back by hand.

huddle is a Claude Code plugin and one Rust binary with two jobs:

- **Routing.** A local router sends each model request to the provider the model
  belongs to, and every `claude-*` request to Anthropic untouched.
- **Delegation.** A task goes to another coding CLI, working in your folder or the one `--dir` names.
  Claude reads the diff and the report, then accepts or returns it.

## Quick start

1. Add the marketplace and install the plugin in Claude Code:

   ```text
   /plugin marketplace add MuhmdRaouf/huddle
   /plugin install huddle@muhmdraouf
   ```

2. Run `/huddle:setup`.
3. Restart Claude Code once, so it reads the proxy settings.
4. Run `/huddle:zai:setup`. A key page opens in your browser: paste your Z.ai key. Setup finishes on its own when you save it; nothing else to run.
5. Pick a GLM model in `/model`, or delegate a task:

   ```text
   /huddle:run opencode "add a test for the parser"
   ```

## Installation

huddle runs on macOS and Linux, on amd64 and arm64. There is no native Windows
build; on Windows, run Claude Code and huddle inside WSL.

### What `/huddle:setup` changes

1. The `huddle` binary, in `~/.local/share/huddle/bin/`.
2. A `huddle` link in `~/.local/bin/`, so `huddle` works in any terminal whose
   `PATH` has that folder. Setup says so when it does not.
3. The router, started on `127.0.0.1:4835`, and the local CA.
4. Claude Code's `settings.json`: the proxy and CA settings.

`huddle uninstall` undoes every one of them, restores `settings.json` byte for byte (one exception: an address of an earlier huddle router, on the default port or huddle's own, in `HTTPS_PROXY`, `https_proxy` or `ANTHROPIC_BASE_URL` is taken out rather than put back, since that router is stopped; `ENABLE_TOOL_SEARCH` and `NODE_EXTRA_CA_CERTS` are taken out with it when they hold huddle's own values), and then deletes huddle's own folders: the CA and its key, every binary, the config, the state (the request history included), the cache and the runtime folder. It prints one `removed <path>` line per folder, and `left in place: <path> (<reason>)` for a folder it will not delete. A run that restored `settings.json` or stopped the router ends with `Restart Claude Code: open sessions still point at the stopped router.` When the router cannot be stopped, it says `could not stop huddle-router: <why>` and keeps the CA, the state and the runtime folders: run `~/.local/share/huddle/bin/huddle uninstall` again once the router is gone (the first run already removed `~/.local/bin/huddle`).

### How the download is checked

Every download is checked against the release's `SHA256SUMS`. Every release from
0.0.12 also carries a GitHub build-provenance attestation. When `gh` is installed
and signed in, setup and update verify it with `gh attestation verify` and refuse a
binary that fails: nothing is installed and the link stays as it was. The check
accepts only an attestation made by this repo's `release.yml` at the release's own
tag, on a GitHub-hosted runner. When it cannot tell (no `gh`, `gh` not signed in or
too old, a network or GitHub API error, or no answer in 30 seconds) they install on
the checksum and say so in one line, such as
`huddle: checksum verified; attestation not verified (gh is not installed)`.
To verify a binary by hand:

```sh
gh attestation verify ~/.local/share/huddle/bin/huddle-<version> --repo MuhmdRaouf/huddle \
  --cert-identity https://github.com/MuhmdRaouf/huddle/.github/workflows/release.yml@refs/tags/v<version> \
  --deny-self-hosted-runners
```

### Update

1. Update the plugin: `/plugin marketplace update muhmdraouf`, then
   `/reload-plugins`. Claude Code updates the installed plugin when its version
   changes, so plugin changes reach you with a release, not with every push.
2. Run `/huddle:update`. It asks GitHub for the latest published release. When that
   release is newer than the installed binary, or is the version of an installed local
   build, it downloads it, checks it against
   `SHA256SUMS`, switches the `huddle` link and hands the running router to the new binary
   without dropping a connection. It never builds. It exits 0 in every case below except
   the last one.
3. It prints one of:
   - `huddle 0.0.6 → 0.0.7`, plus `Plugin is 0.0.7: run /plugin to update it too.` when the
     installed binary is newer than the plugin;
   - `huddle 0.0.7 (local build) → 0.0.7` when the published build replaces a local build of
     the same version;
   - `huddle 0.0.6 is the latest published version. Nothing to update.` when the plugin is
     not ahead;
   - `huddle: could not check for updates (GitHub unreachable). You stay on 0.0.6.`
   - `huddle: the binary is 0.0.6 but the plugin is 0.0.7, and no newer release is published.
     Run /huddle:setup to build 0.0.7.`, exit 1: the plugin is ahead of the binary.

   A failed checksum installs nothing and leaves the old binary in place. It does not touch
   `settings.json`.

### Uninstall

1. `/huddle:<p>:remove` for each provider you set up.
2. `huddle uninstall`. This deletes the request history in `~/.local/state/huddle/`.
3. `/plugin uninstall huddle@muhmdraouf`.

### From 0.0.5 to 0.0.6

The five providers are part of the `huddle` plugin. Remove the five provider
plugins (zai, kimi, deepseek, minimax and qwen) in `/plugin`, update huddle, and
run `/huddle:setup` again: it names each old plugin it finds. Then use
`/huddle:<p>:setup`; an old key in the keystore is kept.

## Providers

<p align="center">
  <img src="assets/banners/zai.svg" alt="Z.ai GLM: GLM models in Claude Code, through huddle" width="32%">
  <img src="assets/banners/kimi.svg" alt="Kimi: Kimi models in Claude Code, through huddle" width="32%">
  <img src="assets/banners/deepseek.svg" alt="DeepSeek: DeepSeek models in Claude Code, through huddle" width="32%">
  <img src="assets/banners/minimax.svg" alt="MiniMax: MiniMax models in Claude Code, through huddle" width="32%">
  <img src="assets/banners/qwen.svg" alt="Qwen: Qwen models in Claude Code, through huddle" width="32%">
</p>

| Provider | Models | Commands |
|---|---|---|
| Z.ai GLM | your choice; newest built-in `glm-5.4` | `/huddle:zai:setup`, `/huddle:zai:remove`, `/huddle:zai:usage`, `/huddle:zai:models` |
| Moonshot Kimi | your choice; newest built-in `kimi-k3.1-pro` | `/huddle:kimi:setup`, `/huddle:kimi:remove`, `/huddle:kimi:usage`, `/huddle:kimi:models` |
| DeepSeek | your choice; newest built-in `deepseek-v4-pro` | `/huddle:deepseek:setup`, `/huddle:deepseek:remove`, `/huddle:deepseek:usage`, `/huddle:deepseek:models` |
| MiniMax | your choice; newest built-in `MiniMax-M3.1-Flash` | `/huddle:minimax:setup`, `/huddle:minimax:remove`, `/huddle:minimax:usage`, `/huddle:minimax:models` |
| Alibaba Qwen | your choice; newest built-in `qwen4-max` | `/huddle:qwen:setup`, `/huddle:qwen:remove`, `/huddle:qwen:usage`, `/huddle:qwen:models` |

`/huddle:<p>:models` lists the provider's models by name, never by id and without prices: first the ones huddle knows, out of what the provider's own list returns (the built-in list when that list cannot be read); then the ones that list returns and huddle does not know yet, marked `new` (a model newer than this release: at most 20 show, and a last line counts the rest); then any model that is ticked or already in `/model`, so it can be unticked. A new model is never added by itself: only a tick writes it, with a name made from its id, no price until a huddle release names it, and no default effort. The list marks a ticked one `/model` does not hold yet `not in /model yet`, with the `add` that writes it. Two models with the same name show their ids in brackets. An id from the provider's list shows only when it is plain: ASCII letters, digits, `.`, `-` and `_`, an optional `[1m]` at the end, at most 96 bytes; a list with more than 500 ids counts as unreadable. Inside Claude Code it then asks in Claude's dialog which of those models to keep in `/model` (the current picks marked `picked`) and runs `set` with your answer; cancelling the dialog changes nothing. It opens no browser: it prints the link to the dashboard's tick list for that provider, `http://127.0.0.1:<port>/#providers?provider=<p>`, and `huddle provider <p> models --open` opens that page. `/huddle:<p>:models add "<name>"` puts one in `/model` and writes its agent at once, or tick them on the dashboard; `add`, `remove` and `set` take a model's name (any case, quoted when it has spaces, such as `"GLM 5.3 Flash"`) or its id, and refuse anything else with the list of names. Each model shows under its name, such as `GLM 5.3 Flash`; a label you gave a row yourself stays. A row an earlier huddle wrote counts as huddle's, so `set` and `remove` take it out; a row you changed stays. Restart Claude Code to see it.
In a terminal, `huddle provider <p> models` is a checkbox list: up/down or j/k move, space ticks, enter saves like `set`, esc or q leaves without change.

`setup` checks the key with the provider, enables the lane, starts the router and
adds the models to `/model`. A provider it cannot reach reads as
`ready, key not checked`, with the setup command to run again once online; the
lane keeps serving. `remove` takes the lane, the `/model` entries, the
agents and the key back out; the other providers keep serving. A remove that
took anything out ends with `Restart Claude Code: sessions using a <p> model
fail until then.` `usage` shows
requests, tokens and estimated cost per model, for today and the last 7 and 30 days.

### How a key gets in

- **From Claude Code:** `/huddle:<p>:setup` opens a one-time key page on
  `127.0.0.1`. Paste the key there: the page checks it, finishes the setup and
  closes itself after 10 seconds. The command waits up to 100 seconds and prints the
  ready report; after that the next prompt in Claude Code prints it once. A key the provider refuses is never stored,
  and never replaces a stored one.
- **From a terminal:** `huddle provider <p>` walks you through it. It asks for the
  key with the echo off.
- **From a script:** set `<P>_API_KEY` (`ZAI_API_KEY`, `KIMI_API_KEY`,
  `DEEPSEEK_API_KEY`, `MINIMAX_API_KEY`, `QWEN_API_KEY`), or pipe the key into
  `huddle provider <p> key`.

A key never travels in a chat, an argument or an output line.

### Where keys live

In the OS keystore: the macOS Keychain, or the Secret Service on Linux.

### Agents

Setting a provider up writes its agents into `~/.claude/agents/`: one agent per
ticked model, named by the bare model, for example `glm-5.4`. Claude can hand work to that model by
name. A provider you never set up shows no agents, and `remove` deletes them.

## Delegation

Hand a task to another coding CLI: `claude`, `codex`, `opencode`, `omp`, `pi`,
`zcode` and the rest of the harness table. `/huddle:setup` with no argument
lists the installed harnesses first — ready, then broken with the reason — and
names the rest; the dashboard's Harnesses page shows the same two groups.

1. `/huddle:run <harness> <task>` starts the harness in your current folder, or
   the folder `--dir <path>` names. Huddle makes no worktree: pass a worktree's
   path with `--dir` when you want isolation. It waits for the
   result; `--background` returns at once. `--readonly`, `--exec` and `--write`
   set what the harness may do.
2. `/huddle:status` lists the jobs; a job whose driver died shows as dead.
3. `/huddle:result <job-id> --diff` shows the report and the change.
4. `--accept` lands it as a commit (`--no-commit` leaves it in the working
   tree), or `--return "<feedback>"` sends it back for another attempt. When the
   folder had uncommitted changes before the job started, the commit holds only
   the files the job changed: your own changes stay uncommitted and unstaged. A
   file that holds both is refused before anything is staged; take it with
   `--accept --no-commit` and commit it yourself. Edits you make while the job
   runs count as the job's.
5. `/huddle:cancel <job-id>` stops it and leaves the folder as it is.

The harness edits the folder directly, so one job works in a tree at a time:
while a write job runs in a folder, or in a folder inside it or around it, any
other job there is refused, and a write job is refused beside any running job.
Readonly and exec jobs may share a folder with each other. A folder is not a sandbox: the harness can still reach the rest of
the machine as this user.

## MCP

The plugin gives Claude Code the huddle tools as an MCP server, so it can call them without a slash command. One server, `huddle`, serves the tools over the router's `http://127.0.0.1:${HUDDLE_ROUTER_PORT:-4835}/mcp` (the port follows `HUDDLE_ROUTER_PORT`). The tools need the router up, and the plugin starts no process of its own.

`/mcp` over HTTP answers only a request that carries huddle's token, so another program on this machine cannot call the tools. You never handle it: `/huddle:setup` and the router make it (32 random bytes in `~/.local/state/huddle/mcp-token`, mode 0600), the plugin's `headersHelper` runs `huddle mcp headers` to hand it to Claude Code, and `huddle uninstall` removes it. `huddle router status` shows `mcp: token ok`, or what is wrong and to run `/huddle:setup`. If `huddle` shows as needing authentication in `/mcp`, the plugin and the binary are on different versions: run `/huddle:update`, then reconnect.

| Tool | What it does |
|---|---|
| `huddle_run` | Starts a task on a harness in a folder; waits for the report, or returns the job id with `background`. A cancelled call, or a job record unreadable for about a minute, ends the wait; the job keeps running |
| `huddle_status` | Lists the delegated jobs of the repository in `dir` (`dir` is required), or every repository's live jobs, with why one is stuck or failed |
| `huddle_result` | Reads a job's report and diff; `accept`, `accept_no_commit` or `return` with feedback decides it |
| `huddle_cancel` | Stops a job and leaves its folder as it is |
| `huddle_usage` | Tokens (fresh, cache read, cache write, output), requests, errors and API price from the history, by provider, model, session or project, for 15m to 90d or a from-to window; flags how many requests have no price |
| `huddle_quota` | Each set-up provider's plan or balance and its resets, or "router down, quota unknown" |
| `huddle_providers` | Each provider's lane, whether a key is stored (never the key), models, agents and next step |
| `huddle_router_status` | Whether the router answers, its pid, version, lanes and Anthropic path, or the last exit line and the start command |
| `huddle_errors` | Failed requests grouped by provider, model, status and plain reason |
| `huddle_router_log` | The router's event and request lines, like `huddle router log`: the last 40, or `lines` of them; a `since` window answers up to 2000 lines |
| `huddle_version` | The huddle version, whether the router is up and the binary's path |

- **`dir`**: the router has no caller folder, so `huddle_run`, `huddle_status` (without `all_repos`), `huddle_result` and `huddle_cancel` need `dir` and answer a tool error naming it when it is missing.
- **The router** serves the tools by the router on the loopback only: it answers a Host of `127.0.0.1:<port>` or `localhost:<port>` and an Origin of the same two, never a dashboard host.
- No tool returns a key, prompt text or a header value.

## Dashboard

Open `http://127.0.0.1:4835/` while the router runs. The page updates live,
works on a narrow screen and loads nothing from outside the router.

The top bar holds one time-picker button that every page follows. It opens a
panel with the quick ranges (15 min, 1 hour, 24 hours, 7, 30 or 90 days) and an
absolute From and To; the absolute range cannot start before the kept history,
the last four applied ranges sit under it, and the footer holds the Local/UTC
switch with the zone name and offset. Beside the button, « and » move the range
back and forward by its own length and a zoom-out button doubles it, staying
inside the kept history and up to now. The choice is remembered. The page draws
its own menus and date picker, with full keyboard control, and uses no browser
select or date input. An absolute range is set by typing `YYYY-MM-DD HH:MM` in the From
and To fields (a date alone is 00:00, or 23:59 for To) or by picking in the grid;
text that is not a real time shows a message and disables Apply.
Next to it, a zone switch reads `Local (UTC+2)` or `UTC`: every time on the page,
the date picker and the day bars of the cost-per-day chart follow it, and the
choice is remembered in the browser. The page sends the browser's offset with a
history request, so a day is a day of the chosen zone. The offset is the one the
browser has now: a range that crosses a daylight-saving change keys the days
before the change one hour off.

Beside the range picker sit a refresh-now button and a refresh picker (`Off`, `Realtime`,
`1s`, `5s`, `10s`, `30s`, `1m`, `5m`, `15m`, `30m`, `1h`; `1s` by default), drawn as one
control. The live snapshot is fetched at the chosen interval; history panels are
fetched at the same interval but never more often than every 5 seconds. `Off`
fetches nothing on a timer; refresh-now and a range change still fetch. A hidden
tab fetches nothing and fetches once when it shows again. The choice is remembered
in the browser and shared by every page.

The pages that show the recent requests (Requests, Errors, Agents, Router and an open sheet) do not
refetch the whole list. The page keeps the 200 newest rows by id and asks for the rows created or
changed after the newest `rev` it holds: `GET /huddle-router/state?recent_after=<rev>&boot=<started_ms>` answers only
those rows, and `/huddle-router/live?recent_after=<rev>` sends the shared slim `snapshot` event and then
a small `rows` event of the same kind for that tab. A row's `rev` moves when it is created and when its
agent or tokens are credited from the session logs. `boot` is the start time of the router that numbered the `rev`: when it is not this router's (or the `rev` is above its
newest) the answer is the whole ring with `recent_reset`, so a restarted router never mixes with the old rows. A value
that is not a number is a 400. The tables of
Requests, Sessions and Agents patch row by row: a row that did not change keeps its place on the page,
so a text selection or a hover stays, and a new row fades in once (not with reduced motion).

`Realtime` opens one event stream instead of a timer: the router pushes the snapshot
when it changes (at most four times a second, a keep-alive every 15 seconds) and
refresh-now is greyed out while it is on. If the stream drops, the picker reads
`Realtime (reconnecting)`; the page retries, and after three failed tries it polls
every second until the stream is back. The stream carries what `/huddle-router/state`
carries and refuses a request from a foreign Origin; at most 8 streams stay open.

The lists carry one shared filter bar, and a list's view lives in its page's hash:
`#requests?status=error&model=a,b&-lane=anthropic&dur=30000..&sort=-dur&range=24h&q=glm`.
`key=a,b` includes values, `-key=a` excludes one, `key=lo..hi` (either end optional) filters a
number range, and `sort`, `q`, `range` (or `from` and `to`) and `cols` carry the rest of the view.
A comma inside a value is written `%2C`; keys the page's spec does not name are dropped. A pasted
link reopens the exact view. Clicking a value in a table cell filters by it, shift-click or
alt-click excludes it, and the + and - beside a value in a request drawer do the same from the
drawer; on a narrow screen a tap keeps opening the drawer. Requests runs on this bar: one table
over live and history whose rows the server filters, sorts and pages, headed by a results line
(`1–100 of 4,812 · sorted by Time desc · last 24 hours`) with Prev and Next. Sessions runs the
same bar over the sessions the router holds: the page filters and sorts its rows from the hash
(`#sessions?state=working,needs_you&project=huddle&sort=-last`), and the bar's value counts come
from its own rows. Agents runs it over the live agents (state, kind, project, model, worktree);
its Requests and Tokens columns come from the agent totals of the picked range and their headers
name that range, and an agent's cell links to `#requests?agent=<session>:<agent>`, which opens
Requests filtered to that agent.

On a phone (under 720 px) a list with a row drawer and four or more columns stays one table and
keeps only its priority columns over a sticky first column: Requests shows Time, Status and
Model, Sessions shows State, Session and Last activity, Agents shows State, Agent and Session;
the hidden columns live in the row drawer. Its filter bar becomes a `Filters (3)` button beside
the search box (Requests) that opens a bottom sheet holding the facets, their values and the
chips; Done, the backdrop or Esc closes it and focus returns to the button. Lists without a row
drawer, or with under four columns, keep the stacked cards they had.

The sidebar groups the twelve pages into five groups: Now (Overview, Needs
you, Sessions, Agents), Traffic (Requests, Providers), Spend (Usage),
Workspace (Projects, Worktrees, Jobs) and System (Harnesses, Router). The
Requests badge shows the failed requests of the last 15 minutes when there
are any, and the requests per second otherwise. The command palette finds
Requests by typing `errors` and Usage by typing `models`.

Every list has four states. Loading draws eight skeleton rows in the shape of
the table. When a history read fails, the list keeps its last rows dimmed under
a status line that names what failed and when the shown data is from, with a
Retry button that runs the page's load again. An empty list with filters names
how many filters it dropped and offers to remove the last one or clear all; an
empty list without filters says why and what to do next. A value a row never
recorded reads as an em dash with the reason on hover, never as 0.

It shows:
- Overview: four rows that answer the four questions before any chart, each opening its page (needs you: the count and the top item; healthy: router, providers and the 15 minute error rate from the history totals; running: sessions, subagents and requests in flight; cost: the API price today and in the range, with the plan quota), the top five things that need you, traffic stacked by provider, providers and the working sessions.
- Needs you: every question, out-of-quota or failing provider, router fault, job to review, failing setup check and full context, grouped by kind. A session that only ended its turn is not on it.
- Sessions (the sessions the chosen range lists: a request in it, or a live one; the shared bar
  filters on state, project, model and activity), Agents (main agents, subagents and open
  background tasks; the shared bar filters on state, kind, project, model and worktree, and the
  Requests and Tokens columns count the picked range from history), Requests.
- Requests: one table over live and history that the server filters, sorts and
  pages (provider, failure reason, agent, upstream id and API price); rows that
  arrive while you read count in an `N new` pill, and clicking it reloads page 1.
  A link from an earlier release (`#requests?mode=history&model=x`) opens with
  its filters; the mode key itself is dropped. Its By cause view groups the
  errors by provider and cause with the fix for each, draws the error rate per
  provider over the range and explains what each cause means; a group opens the
  list filtered to its lane and reason, and an old `#errors` link opens the view
  in place.
- Usage, with the Claude plan windows when Anthropic's replies carry them: every
  provider's plan or balance, cost per day by provider, what the cache saved,
  and a projects by models matrix. Its By model table carries the model facts
  the old Models page held — provider, error rate, first-token time, token
  split, cache hit, API price and cost per 1M total tokens — with a provider
  facet on the bar; a model cell opens Requests filtered by that model, and an
  old `#models` link opens the table in place.
- Providers: one table with each provider's live status (Working, Out of quota,
  Failing, Needs a fix, Not set up), plan windows or balance with the reset,
  requests, errors by cause, first-token time, tokens, API price, models,
  agents and next step. A row opens the key, lane, `/model` entries and
  commands, and `#providers?provider=<p>` opens that provider's row. Its
  Models list, read when the row opens, holds the same models as
  `/huddle:<p>:models`, by name with a `new` tag, and ticks which models
  `/model` shows; a tick saves at once, and Claude Code shows it after a
  restart. The picker works on the loopback and through a listed dashboard
  host (see below). The drawer says how many of the provider's models are in
  `/model`, out of the models its list holds.
- Projects (one row per git repository), Worktrees (grouped by repository, with
  Stale and Uncommitted filters and the command that removes one) and Jobs
  (finished jobs stay for the chosen range, with outcome and review state).
- Harnesses and Router, with the last router events and a failing Anthropic path
  named on the Overview.
- Projects, Worktrees and Jobs per repository.
- Harnesses: the installed ones, ready first, with the reason a broken one gives
  and how long ago the check ran (a fresh check each minute while the page is
  open); the tools that are not installed sit in a folded group. Router: requests per second, router overhead p50 and p95,
  upstream failures by phase, the parent and worker with restarts, the last events
  and a failing Anthropic path named on the Overview. Pages stop polling while
  their tab is hidden.

The sidebar badges read as ratios, for example providers set up out of five.

The state, live and history answers never hold prompt text, tool output, keys or header values.

With capture on (`huddle capture on`; `huddle capture off` keeps what is stored, `huddle capture forget` deletes all of it), the text of a request is stored in `~/.local/state/huddle/text/text.db` and
served only by `GET /huddle-router/text?capture=<id>`: GET only, `Cache-Control: no-store`, the same Origin check as
the live feed, no token. It answers on the loopback and on every dashboard host, so anyone who can open a dashboard
host can read the stored text. A missing id or store answers 404. A message is cut at 1 MiB and the whole answer
at 8 MiB (`cut` and `cuts` say what was shortened), two reads run at once, and a third waits up to 5 s, then gets 503.
A request's drawer on the Requests page loads this text when it opens and shows it as plain text, with a copy button for
the input and for the output.
Stored text is compressed: parts of 256 bytes or more are kept zlib-compressed in `text.db`, and the endpoint
answers plain text (a part that does not unpack reads `[not readable]` and sets flag 16).
A request or answer sent with a `content-encoding` other than `identity` stores no text and its
record shows as lost: huddle has no decoder.
`huddle capture forget` tells the running router first, so a request still running then stores no text; its
byte and token counts in `huddle.db` stay.
The router prunes stored text past `[capture] keep_days` (7) or `max_mb` (2048), with capture on or off: once at
each start and then every hour. At each start it first deletes, once, every stored message part no stored request
uses, so text an older router left behind never outlives its keep; the start does not wait for either, and the log
lines hold counts only.

Before a text is stored, huddle replaces with `[redacted]` the provider keys it holds — a lane's key is held once
huddle has used it, so a key pasted before its provider's first request is stored as written — and anything that
starts like a known secret. A key shape is a prefix followed by a run of at least 8 letters, digits, dots,
underscores or dashes, and the prefixes are `sk-ant-`, `sk-`, `sk_live_`, `ghp_`, `gho_`, `ghu_`, `ghs_`, `ghr_`,
`github_pat_`, `glpat-`, `glrt-`, `xapp-`, `xoxa-`, `xoxb-`, `xoxp-`, `xoxr-`, `xoxe-`, `xoxs-`, `AKIA`, `ASIA`,
`AIza`, `rk_live_` and `npm_`; `npm_` asks for at least 30 letters or digits, so `npm_config_cache` and its kin stay
readable. `Bearer <token>` and `bearer <token>` (a token of at least 8 characters), a JWT (three base64 parts joined
by dots, starting `eyJ`) and a private key block (`-----BEGIN ... PRIVATE KEY-----` through its `-----END` line) are
replaced too. In a URL, the password of `scheme://user:password@host` and the whole user of `scheme://token@host`
are replaced, and the rest of the URL stays. A key in a shape not on this list is stored as written. A streamed answer
is stored as readable text, not as raw frames: its pieces are joined per block first, so a secret the model streams
back in pieces is replaced too. This is a seatbelt, not a wall: a password outside a URL with no telltale prefix,
personal data, a secret split by JSON escapes and a secret split across two blocks of an answer are stored as written.

### Open it at your own domain

1. `huddle add-dashboard-host huddle.example.com` (or `/huddle:add-dashboard-host huddle.example.com`)
   lists the name in `~/.config/huddle/config.toml`. The router picks it up
   within 2 s, with no restart. Names are stored in lower case.
2. Point your reverse proxy at the router. A Caddy block:

   ```caddy
   huddle.example.com {
       reverse_proxy 127.0.0.1:4835
   }
   ```

   The proxy must pass the `Host` header through unchanged, as Caddy does by
   default; with nginx, add `proxy_set_header Host $host;`. A proxy that
   replaces it with `127.0.0.1:4835` makes the model picker answer 403.

3. `huddle remove-dashboard-host huddle.example.com` takes the name back out.
   `huddle router status` lists the hosts.

A listed host reaches the page, `/huddle-router/state`,
`/huddle-router/live` and the model picker (`/huddle-router/models`) and
nothing else: model requests, keys and the health check answer 421. The picker
answers only when the Host is exactly the listed name (no port, no trailing
dot) and, for a tick, the Origin is exactly `https://<that name>`, the browser
says `same-origin` and the body is JSON. So whoever can open the dashboard
through a listed host can tick and untick a set-up provider's models there,
which changes `~/.claude/settings.json` and `~/.claude/agents` on this machine:
put the host behind your own access control. The picker never reads or sets a
key and never adds a provider. A page from another site cannot read the dashboard's data:
a browser read the router sees as cross-site is refused unless its Origin is
the loopback or a listed host. Requests with no browser metadata — curl, the
CLI, the MCP — work as before. The page has no login, so keep the domain on a
network you trust. A `config.toml` that does not parse when the router starts
leaves the loopback as the only way in; one that breaks while the router runs
keeps the hosts it had. The error is in `router.log`, in `huddle router status` and in the
dashboard's banner.

## Commands

Slash commands in Claude Code. `<p>` is `zai`, `kimi`, `deepseek`, `minimax` or `qwen`.

Each one runs only when you type it, except `/huddle:run`, which Claude may also run to delegate a task.

| Command | What it does |
|---|---|
| `/huddle:setup [harness]` | Install the binary and wire Claude Code to the router; with a harness, show whether that CLI is ready |
| `/huddle:update` | Install the latest published release when it is newer and hand the router over |
| `/huddle:run <harness> <task>` | Run a task on another coding CLI in this folder or `--dir`; `--background` returns at once |
| `/huddle:status [job-id]` | Show every delegated job, or one in full |
| `/huddle:result <job-id>` | Read a job's report and diff, then `--accept` it or `--return` it with feedback |
| `/huddle:cancel <job-id>` | Stop a job |
| `/huddle:add-dashboard-host <host>` | Let a domain of yours open the dashboard |
| `/huddle:remove-dashboard-host <host>` | Take that domain back out |
| `/huddle:capture [on\|off]` | Show or switch whether huddle stores request text (off by default) |
| `/huddle:<p>:setup` | Check the key, add the lane, the models and the agents |
| `/huddle:<p>:usage` | Requests, tokens and estimated cost per model |
| `/huddle:<p>:remove` | Take the lane, the `/model` entries, the agents and the key back out |

Words in a terminal:

| Word | What it does |
|---|---|
| `huddle` | Where you stand: the router, each provider's key and lane, and the next command to run |
| `huddle help` | Every word, grouped |
| `huddle provider` | List the providers |
| `huddle provider <p>` | Guided setup for one provider: key, check, lane |
| `huddle provider <p> key\|setup\|remove\|usage` | One step of that flow |
| `huddle run`, `status`, `result`, `cancel` | Delegation, as above |
| `huddle router start\|stop\|status` | Run, stop or check the router |
| `huddle add-dashboard-host`, `remove-dashboard-host` | Dashboard domains |
| `huddle capture [on\|off]` | Show or switch whether huddle stores request text; off by default |
| `huddle setup`, `uninstall`, `version` | Install, undo, print the version |

An unknown word or action is answered with the list of valid ones and is never echoed back, in case it was a key.

Every word the binary answers, every file it writes and every environment
variable it reads is in [`docs/USAGE.md`](docs/USAGE.md).

## How it works

`/huddle:setup` installs the binary and points Claude Code at the router. From
then on, the model picked in `/model` decides where each request goes, and the
dashboard shows what happens.

### Architecture

One binary, three layers. Dependencies point down only:

```text
crates/huddle          the one binary: one file per word (setup, run, status,
     │                 result, cancel, hook, uninstall, dashboard hosts,
     │                 router/*, provider/*). Builds Env and Paths once in main
     │                 and passes them down.
     ▼
huddle-daemon          the router's run loop: one parent per user that holds the
                       port and restarts its worker, handover, start and stop,
                       the providers.toml and dashboard-hosts watchers and the
                       `/mcp` mount.
huddle-dashboard       the dashboard page and every answer it reads: state, live
                       feed, history views, quota, and the feed's readers and
                       checks (wiring, keys, jobs, plugins, harnesses).
huddle-router          the proxy: lanes, the key swap, the Anthropic default,
                       and the live state the requests fill.
huddle-setup           the install, the settings patch and its undo.
huddle-jobs            the job model, its records and the one launch path.
huddle-history         the request history in `huddle.db`.
huddle-mcp             the MCP tool registry, served over stdio by `huddle mcp` and over HTTP at the router's `/mcp`, mounted by the daemon.
huddle-harness         the harness table and its runners.
huddle-sessions        Claude Code's session logs and the projects' worktrees,
                       read only.
     │
     ▼
huddle-catalog         provider data and routing.
huddle-pki             the local CA and the leaf certificates.
huddle-keystore        keys in the OS store.
huddle-procs           processes.
huddle-config          state paths, the config file and the wall clock and its date math.
```

Two crates sit beside the layers and never ship in the binary:
`huddle-testkit` (temp homes, ports, a fake upstream, a fake harness) and
`huddle-release` (the release notes, a changelog section and the size check).

Each crate has one job and a concrete error enum. Expected failures are values:
no `unwrap`, `expect` or `panic!` outside tests. The release profile aborts on
panic, so the router's request paths never panic.

### Routing

1. The router listens on `127.0.0.1:4835` (`HUDDLE_ROUTER_PORT` moves it).
   Its health check is `/huddle-router/health`; it also reports `open_files_limit` and
   `open_files`, sampled once at start and then every 10 s. The worker raises its open-file
   limit to 8192 (or the hard limit) at start, and an accept error writes at most one log
   line a minute. `history_dropped` counts the finished requests the history lost since the
   router started: a full write queue, a failed write or a database that would not open.
   While a settings file does not parse, `config_faults` lists each one with its `mode`:
   `reduced` (broken at start) or `last_good` (broke while the router ran); the check stays
   healthy.
2. Claude Code reaches it through `HTTPS_PROXY`, and trusts it through the local
   CA in `NODE_EXTRA_CA_CERTS`. A proxy or CA of your own is never touched.
3. Each enabled provider has one lane. A request picks its lane by catalog id,
   then by the longest model prefix.
4. A `claude-*` model, or a model no lane claims, reaches Anthropic unchanged except the
   hop-by-hop headers and `accept-encoding: identity`, so its answer is read for tokens.
   When Anthropic offers HTTP/2, every session's requests share one HTTP/2 connection;
   otherwise each request rides its own HTTP/1.1 socket. `[router] http2 = false` in
   `config.toml` keeps HTTP/1.1, from the next router start. A WebSocket upgrade and every
   provider lane always use HTTP/1.1.
5. A provider request is forwarded unchanged except the destination, the key
   swap and the hop-by-hop headers. Qwen's `context_management` field is the one
   body edit.
6. A request body streams through. The router keeps the first 1 MiB to send the
   request again and reads at most 256 KiB ahead of what the upstream has taken, so
   a body holds at most replay prefix + window + one frame (1 MiB + 256 KiB + up to
   64 KiB), however large the upload. A body over 1 MiB that meets a dead pooled
   socket is not retried by the router: the client gets the cut and retries.

The daemon re-reads `~/.config/huddle/providers.toml` every 2 s, so
adding or removing a provider needs no restart. A file that does not parse never
stops the router: see Troubleshooting. A binary update, or a memory
footprint past 1 GiB, hands the socket to a new process while the requests in flight
drain: the old router closes idle connections at once and exits after the last
request ends, or after 10 minutes.

### History

A finished request is one row in `huddle.db`, which holds no prompt, key or header value (`text.db` does, with capture on, see above).
Rows are kept `[history] keep_days` days in `config.toml`, 90 by default. While
`config.toml` does not parse (a `keep_days` that is not a positive whole number included), no
rows are pruned: the router log and the dashboard's banner say why, and the dashboard's history
views show every kept row. The
dashboard's time picker (15 min to 90 days, or an absolute from-to), the session and
project totals and the request search read it. Claude models are priced
at API list rates and shown as API-equivalent.

The router keeps live counts and its own CPU and memory in memory only; a
restart clears them. Claude Code's session logs under `~/.claude/projects/` give
each session's title, path, branch, subagents, context and token counts; they
are read only, and only while a dashboard page is open. `git worktree list`
gives the worktrees.

### Files

Files huddle writes on your machine:

| Path | Holds |
|---|---|
| `~/.config/huddle/` | `config.toml` (dashboard hosts, `[history] keep_days`), `providers.toml`, `harnesses.toml`, `keys/<p>` (a key file, mode 0600, only where no OS keystore holds the key) |
| `~/.local/share/huddle/` | `bin/` (the binaries and the `huddle` link), `ca/` (`huddle-ca.pem`, `huddle-ca-key.pem`) |
| `~/.local/bin/huddle` | A link to `~/.local/share/huddle/bin/huddle`, removed by `huddle uninstall` |
| `~/.local/state/huddle/` | `huddle.db`, `router.log` and `router-events.log` (each with five older files), the settings and provider ledgers, `jobs/` (private: `jobs/`, each repo folder in it and each job's folder are 0700, a job's files 0600) |
| `$XDG_RUNTIME_DIR/huddle/` (else `~/.local/state/huddle/run/`) | `router.toml`, `router.lock`, `handover.sock` |
| `~/.cache/huddle/` | the launcher's download in flight and `build.log` |
| `~/.claude/settings.json` | the proxy and CA settings and the `/model` entries, undone by `huddle uninstall` |
| `~/.claude/agents/` | huddle's managed agent files, including each set-up provider's models |

## Troubleshooting

### Setup and recovery

1. `/huddle:setup` runs `plugin/dist/run setup`, a POSIX sh script. It downloads
   the release for this OS and CPU over https only (a redirect that leaves https
   is refused) and checks it against `SHA256SUMS`, or builds
   the checkout with `cargo` while no release is published. It prints one line
   before each download attempt and one before a build, naming the URL or the
   build log (`~/.cache/huddle/build.log`), so a long wait explains itself.
   When the download fails for another reason (offline, DNS, TLS, a timeout, a
   full disk, no `curl`), it names that cause and never builds: it keeps an
   installed huddle that still runs and sets up with it, and stops when there is
   none. `/huddle:update` keeps the installed version and reports the error.
2. The binary lands at `~/.local/share/huddle/bin/huddle-<version>`, with a
   `huddle` link to it.
3. `huddle setup --install` creates the local CA, starts the router, patches
   `settings.json` and records every change in a ledger. Nothing changes before
   it runs.
4. The SessionStart hook brings a stopped router back after a crash or a
   reboot. The UserPromptSubmit probe restarts a dead router, at most once a
   minute. A hook exits 0 on any failure and never blocks a session.
5. `huddle uninstall` undoes every patch and restores `settings.json` byte for
   byte.

- **The router will not start.** `huddle router status` prints the start command and the log path; `~/.local/state/huddle/router.log` names the failure.
- **`config.toml` does not parse.** It does not parse when it is not TOML, and also when it holds a section or key huddle does not know (`[capture] keepdays`), a value of the wrong type (`http2 = "no"`), or a value its setting refuses (`keep_days = 0`, a dashboard host that is not a bare name). The line names the key when it is a plain word, never a value. The router still starts and serves Claude models. Started on the broken file, it serves no provider model (each such request gets a 400 naming `config.toml`), captures nothing, trusts no dashboard host and deletes nothing. A file that breaks while the router runs keeps the router's last good settings and stops every prune. `router.log` names the file once, with the key and its line, or the line and column of a syntax error, never its text. Fix the file: the router takes it within 2 s, with no restart.
- **`providers.toml` does not parse.** `huddle router start` and the session-start hook still start the router, and `router start` prints one line naming the file with the line and column. A router started on the broken file serves Claude models only: a provider model gets a 400 naming `providers.toml`. A file that breaks while the router runs keeps the lanes it had. `/huddle:<p>:setup` and `/huddle:<p>:remove` refuse the broken file with the same line and leave it as it is. An empty or missing file is not broken: it enables no provider. Fix the file: the router takes it within 2 s, with no restart.
- **Where a broken file is shown.** The session start in Claude Code, `huddle status` and `huddle router status` (as their first line), the banner at the top of every dashboard page and `router.log` all say the same sentence: the file, the key and its line (or the line and column of a syntax error), `fix it`, and what huddle does until then. The status words ask the running router how it took the break (its health answer lists each broken file under `config_faults` with `reduced` or `last_good`); with no router running they say what its next start does. None of them shows the file's text.
- **The router crashed.** `huddle router status` shows `parent pid`, `worker pid` and `restarts`; a crashed worker comes back on its own within a second (status reads `restarting` until it answers) and `huddle router log` names how it ended (`worker exited (signal 9), restarted in 0 ms`). `huddle router stop` ends both.
- **Requests fail with 407 or 502.** `huddle router status` names the missing part in its `wiring:` line; run `/huddle:setup` again.
- **A key is refused.** Setup names the status the provider sent. Check the key at the provider's key page, then run `/huddle:<p>:setup` again; the stored key stays as it was.
- **Reading the router log.** `huddle router log` prints the last 40 event lines; `--since 2h` limits by time, `--requests` prints request lines and `--all` prints both by time. `router.log` holds every line and rolls at 4 MB; `router-events.log` holds only the event lines (start, handover, exit, path failing, probe, recovered) and rolls at 1 MB, so an outage stays readable for days. Each keeps five older files. The line shapes are in [docs/USAGE.md](docs/USAGE.md#reading-routerlog).
- **A request ends with a 504 while it is still uploading.** An upload that moves no byte for 10 minutes, in either direction, is ended; one that keeps moving, however slowly, never is. `router.log` names the line `phase=upload stalled=client` or `stalled=upstream`.
- **`huddle` is not found in a terminal.** Add `~/.local/bin` to your `PATH`, or run `~/.local/share/huddle/bin/huddle`.

## Development

### Layout

```text
huddle/
├── crates/
│   ├── huddle/                 # the binary
│   │   ├── src/words/          #   one file per word
│   │   └── tests/              #   one e2e file per area
│   ├── huddle-router/          # the proxy, its lanes and the live state
│   ├── huddle-dashboard/       # the dashboard page, its build, its answers and its feed
│   ├── huddle-daemon/          # the run loop, singleton, handover, start, stop, watchers, `/mcp` mount
│   ├── huddle-setup/           # the install, the settings patch and its undo
│   ├── huddle-jobs/            # the job model and records
│   ├── huddle-harness/         # the harness table and runners
│   ├── huddle-sessions/        # Claude Code session logs and worktrees, read only
│   ├── huddle-mcp/             # the MCP tool registry and its stdio and HTTP transports
│   ├── huddle-catalog/         # provider data and routing
│   ├── huddle-pki/             # the local CA
│   ├── huddle-keystore/        # keys in the OS store
│   ├── huddle-procs/           # processes
│   ├── huddle-config/          # state paths, config.toml, the clock and its date math
│   ├── huddle-release/         # release notes, changelog section, size check
│   └── huddle-testkit/         # temp homes, ports, fakes (dev only)
├── plugin/                     # the huddle plugin: commands (including the
│                               #   provider ones), agents, skills, hooks and dist/run
├── .claude-plugin/             # marketplace.json: the huddle plugin
├── docs/                       # USAGE, TESTPLAN, INCIDENTS, DECISIONS, adr/
├── release/size-limit          # the release binary limit, 12 MB
├── assets/                     # banner, logo, mark, app icon, favicons
├── .github/workflows/          # ci.yml and release.yml
├── Dockerfile                  # the toolchain image
├── docker-compose.yml          # mounts the checkout into the image
├── mise.toml                   # pinned tools and the tasks
├── package.json, bun.lock      # the dev dependencies (esbuild), pinned exactly
├── VERSION                     # the release version
└── CHANGELOG.md                # one section per version
```

### Tools and tests

`mise.toml` pins the tools (Rust 1.100.1 with mr-boxington, bun, Python, pre-commit, gitleaks) and holds
the tasks. bun runs the dev tooling: the tools it runs (esbuild, which minifies the dashboard page) are the
`devDependencies` of `package.json`, pinned exactly in `bun.lock`, and `mise run setup` installs them. Nothing
in the dev tooling calls `node` or `npm`.

```sh
mise run setup          # the pinned tools, `bun install` and the pre-commit hook, once per clone
mise run lint           # every pre-commit hook on every file
mise run check          # every gate CI runs: lint, fmt, clippy and the tests
mise run rust:check     # the Rust gates alone
mise run check:history  # secrets and AI attribution in every commit, as CI scans
mise run dashboard:check # parse the joined dashboard script: syntax errors and duplicate top-level names
mise run pins:check     # every tool pin is exact and CI, the Dockerfile and the hooks agree with mise.toml
```

A machine without the mise tools runs the same gates in the toolchain image.
`docker-compose.yml` mounts the checkout, so the image never holds a copy of it:

```sh
mise run docker:check   # the rust:check gates in the image
mise run docker:build   # both static Linux binaries, size-checked
mise run docker:lint    # every pre-commit hook in the image
mise run docker:shell   # a shell in the image, checkout mounted
```

To try the plugin from the working tree, run `claude --plugin-dir ./plugin`.

Tests are hermetic. `HOME`, `CLAUDE_CONFIG_DIR` and the `XDG_*` directories
point at temp directories from `huddle-testkit`. No test touches the real
`~/.claude`, `~/.agents`, `~/.config` or `~/.local`, binds port 4835 or reaches a real
provider: upstreams are in-process fakes.

### Automation

`ci.yml` runs on every push to `main`, every pull request and a manual
`workflow_dispatch`. A plan job skips the parts a change does not touch; a
manual run checks everything.

1. Repository rules: no secrets in the history (gitleaks), no AI attribution in
   the history, every pre-commit hook, and a valid marketplace and plugins.
2. Tests: `cargo fmt` and `cargo clippy` on Linux, the whole suite on Linux and
   macOS, and the router overhead gate alone on its own runner.
3. Release builds: the four binaries, each on a runner of its own CPU, with
   static Linux binaries, and the 12 MB limit on every one.
4. `All checks passed`: the one check branch protection requires.

Every job is capped at 10 minutes. A new push cancels the run in flight on the
same branch.

`release.yml` runs when a tag `v*` is pushed. No workflow creates tags. It
checks that the tag is `v` plus the committed `VERSION`, that the tagged commit
is on `main` and that CI passed on that exact commit, then builds
`huddle-linux-amd64`, `huddle-linux-arm64`, `huddle-darwin-amd64` and
`huddle-darwin-arm64`, each checked against `release/size-limit`, attests them in
a job of its own that runs no `cargo`, builds the notes (the version's
`CHANGELOG.md` section, the checksums and the commit) in a job that can write
nothing, then writes `SHA256SUMS` and publishes the GitHub release
`huddle <version>` from a job that runs no repository code. That job refuses
binaries whose sha256 differs from the digests the attest job recorded, and notes
whose checksums differ from the binaries'.

### Versioning

The root `VERSION` file holds the release version. One string names every
part of a release:

| `VERSION` | Git tag | GitHub release |
|---|---|---|
| `0.0.13` | `v0.0.13` | `huddle 0.0.13` |

- `release.yml` refuses a tag that does not match `VERSION`.
- `plugin/dist/run` carries the version it downloads, and it equals `VERSION`.
- `plugin/.claude-plugin/plugin.json` and the `huddle` entry of
  `.claude-plugin/marketplace.json` carry `"version"`, equal to `VERSION`.
  `mise run pins:check` fails when any of them differs. The release commit
  bumps all four together.
  `/huddle:setup` installs exactly that version; `/huddle:update` installs the latest published one.
- `CHANGELOG.md` has one `## <version>` section per release.
  `huddle-release section <version> CHANGELOG.md` prints it for the tag
  message, and `huddle-release notes` builds the release notes from it.

## Support

<p align="center">
  Built with ❤️ for the Claude Code community.<br>
  If huddle makes your day a little easier, you can say thanks here:
</p>

<p align="center">
  <a href="https://github.com/sponsors/MuhmdRaouf"><img src="https://img.shields.io/badge/Sponsor_on_GitHub-EA4AAA?style=for-the-badge&logo=githubsponsors&logoColor=white" height="36" alt="Sponsor on GitHub"></a>&nbsp;&nbsp;<a href="https://buymeacoffee.com/muhmdraouf"><img src="https://img.shields.io/badge/Buy_me_a_coffee-FFDD00?style=for-the-badge&logo=buymeacoffee&logoColor=black" height="36" alt="Buy me a coffee"></a>
</p>

## License

[GPL-3.0-or-later](LICENSE).

Copyright © 2026 [MuhmdRaouf](mailto:mohammed@raouf.me).
