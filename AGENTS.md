# AGENTS.md

Guidance for coding agents (Claude Code, Codex, Gemini CLI, opencode and others) working in this repository.
`CLAUDE.md` imports this file.

Huddle: a Claude Code plugin with two jobs, shipped as one Rust binary and one plugin:

- **huddle-router**: a local proxy that routes Claude Code's requests to the right provider (zai, kimi, deepseek, minimax, qwen) and sends everything else to Anthropic.
- **delegation**: Claude Code hands a task to another coding CLI (table-driven harnesses: codex, opencode, omp, pi, zcode and the rest), the task runs in its own git worktree, and Claude reads the diff and report and accepts or returns it.

The five providers (zai, kimi, deepseek, minimax, qwen) are commands of the `huddle` plugin.

Commands:

```sh
mise run setup                                  # pinned tools, the dev dependencies (bun install) and the pre-commit hook, once per clone
mise run dashboard:check                        # parse the joined dashboard script; fails on a syntax error or a duplicate top-level name
mise run pins:check                             # every tool pin is exact; workflows, Dockerfile and hooks match mise.toml and package.json; the plugin, marketplace entry and installer carry VERSION
mise run check                                  # every gate: lint, fmt, clippy, tests
mise run test:unit                              # the unit suite only: everything the e2e suite does not run
mise run test:e2e                               # the e2e suite only: tests that start the real binary or a server
mise run test:timing                            # the timing budgets, in a release build: router overhead, d1 speed, p13 on a million rows
mise run docker:check                           # every gate inside the docker toolchain image
mise run docker:build                           # both static linux binaries, size-checked, in docker
cargo test --workspace                          # the whole suite
cargo test -p huddle --test e2e_flow            # one e2e file
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --release -p huddle                 # the release binary (opt-level="s", LTO, panic=abort, strip)
cargo run -q -p huddle-release -- size target/release/huddle  # the binary size limit from release/size-limit
claude --plugin-dir ./plugin                    # load the plugin from the working tree
cargo run -q -p huddle-testkit --bin huddle-check-attribution  # no AI attribution in the history
```

## Layout

- `crates/huddle`: the one binary. `src/words/` holds one file per word: `setup`, `run`, `status`, `result`, `cancel`, `hook`, `uninstall`, `router/*`, `provider/*`. `tests/` holds one e2e file per area.
- `crates/huddle-router`, `crates/huddle-daemon`: the router and its run loop, singleton and handover (in the router, `live.rs` records each request into the rows of `rows.rs`, `finished.rs` turns a finished request into its history row, reason and token counts, `stats.rs` and `recent_counts.rs` count them, and `live_copy.rs` derives a snapshot's rows, buckets and counts from what `live.rs` copies under its lock); the daemon owns start and stop, and the words only print; it mounts `/mcp` on the router's handler (`crates/huddle-daemon/src/mcp_http.rs`), so the router has no MCP dependency, and it builds the dashboard and hands the router its handler, so the router's entry (`server.rs`, `dispatch.rs`) names no dashboard type and serves the page, state, live and history paths through the `admin` handler it is given.
- `crates/huddle-dashboard`: the dashboard. It depends on `huddle-router`, never the other way, and holds every answer the dashboard reads: `dashboard.rs` (the state, live-feed and page answers), `live_view.rs` (shapes the snapshot from a copy of the live state), `history_view.rs` and `history_cache.rs` (the history queries), `join.rs`, `quota.rs` (the quota fetcher), `text_answer.rs` and `feed/` (the readers that fill `DashboardInputs`: wiring, keys, jobs, sessions, plugin and harness checks; the daemon hands it a `FeedSources` with the process-usage reader, the job window and the router-record reader). The dashboard page is the files in `crates/huddle-dashboard/src/dashboard/` (`index.html`, `style.css`, `core.js`, `list.js`, `pages/<page>.js`, `drawers.js`, `boot.js`), joined, minified when esbuild is present and gzipped by `crates/huddle-dashboard/build.rs` (`flate2`, a build-dependency only; the esbuild version `package.json` pins, from `ESBUILD`, the repo's `node_modules/.bin/esbuild` or `PATH`, never another version; a plain build without it embeds the unminified page and warns, and `HUDDLE_REQUIRE_MINIFY=1`, set in CI release builds and the docker image, turns that into a build failure) into `page.html` (always unminified) and `page.html.gz` (the served page) under `OUT_DIR`; the binary holds only the gzipped bytes, which a test caps at 72 KiB, and `huddle_dashboard::PAGE` (the joined text) is read by tests only. `mise run dashboard:check` parses the joined script, the `<script>` body of `target/<profile>/build/huddle-dashboard-*/out/page.html` (or `build/huddle-dashboard/*/out/page.html`, the layout mbx builds), and rejects a duplicate top-level name; the served script is checked by the `e8_minified_page_parses_and_boots` test. `dashboard.rs` serves `PAGE_GZIP`; the crate holds the page tests and the tests of its answers.
- `crates/huddle-config`, `crates/huddle-catalog`, `crates/huddle-pki`, `crates/huddle-keystore`: state paths, the wall clock and its date math, provider data and routing, local CA, keys in the OS store.
- `crates/huddle-harness`, `crates/huddle-jobs`, `crates/huddle-procs`: harness table and runners, job model and records and the one launch path (`huddle run` and the MCP `run` tool both call `huddle_jobs::launch`), processes.
- `crates/huddle-mcp`: the MCP tool registry (typed tools, the `Sources` trait with disk and router implementations) that every transport serves; `huddle mcp` is the stdio transport and `huddle-daemon` serves it over HTTP at `/mcp`.
- `crates/huddle-history`: the `huddle.db` request history: writer, queries, pruning, prices.
- `crates/huddle-setup`: the install, the settings patch and its undo.
- `crates/huddle-testkit`: temp homes, ports, fake upstream, fake harness, the overhead gate's reference process (dev only).
- `plugin/`: what Claude Code installs for huddle (`.claude-plugin/plugin.json`, `hooks/hooks.json`, `commands/` with `commands/<p>/{setup,remove,usage,models}.md` for each provider, `agents/delegate.md`, `skills/delegate/`, `dist/run`).
- `.claude-plugin/marketplace.json`: the `muhmdraouf` marketplace with the `huddle` plugin.

## Architecture

- One router per user. `huddle router serve` listens on `127.0.0.1:4835` (`HUDDLE_ROUTER_PORT` moves it), health at `/huddle-router/health`, files in the XDG folders (config `~/.config/huddle/`, data `~/.local/share/huddle/`, state `~/.local/state/huddle/`, cache `~/.cache/huddle/`; `HUDDLE_CONFIG_HOME`, `HUDDLE_DATA_HOME`, `HUDDLE_STATE_HOME` and `HUDDLE_CACHE_HOME` move one kind, `XDG_*_HOME` moves it when those are unset; the router record, lock and socket sit in `HUDDLE_RUNTIME_DIR`, else `$XDG_RUNTIME_DIR/huddle`, else `run/` under the state folder; a relative value is ignored; folders are 0755 and files 0644, except the CA folder, `jobs/`, each `jobs/<repo>/` and each job's folder (`jobs/<repo>/<id>/` and its `attempt-N/`) 0700, and the CA key, ledgers, `settings.json.pristine` and every file in a job's folder 0600). `providers.toml` lists the enabled providers, re-read every 2 s; one lane per provider, matched by catalog id, then the longest model prefix. `claude-*` goes to Anthropic unchanged except the hop-by-hop headers and `accept-encoding: identity`; a model no lane claims goes to Anthropic.
- One hook. `plugin/hooks/hooks.json` wires SessionStart and a UserPromptSubmit probe that restarts a dead router (`hook prompt-submit`). SessionStart: it runs `${HUDDLE_DATA_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/huddle}/bin/huddle hook session-start`, which does nothing before `/huddle:setup` has run, and when the router is stopped starts it detached and returns. A hook never blocks a session: it exits 0 on any failure and stays silent when it has nothing to say.
- `/huddle:setup` runs `plugin/dist/run setup`, a POSIX sh script that downloads the release for this OS and CPU from GitHub Releases and checks it against `SHA256SUMS` (or runs a local `cargo build` while no release exists), then `huddle setup --install`, which starts the router, points Claude Code's `HTTPS_PROXY` at it with the local CA in `NODE_EXTRA_CA_CERTS`, and records what it changed in a ledger. The patch is idempotent and reversible: `huddle uninstall` restores `settings.json` byte for byte. Binaries live at `~/.local/share/huddle/bin/huddle-<version>` with a `huddle` symlink beside them.
- History: every finished request is one row in `~/.local/state/huddle/huddle.db` (SQLite; no prompt, key or header value, which live only in `text/text.db` when capture is on: off by default, 0600, each distinct message stored once, kept 7 days or 2048 MB), written off the request path and pruned past `[history] keep_days` in `config.toml` (90 by default). `GET /huddle-router/history` answers range buckets, session and project totals and a filtered, paged search to the dashboard, and answers 400 for a key the view does not read and for a single-valued key given twice; Claude models are priced at API list rates and shown as API-equivalent.
- `/huddle:<p>:setup` adds a provider's lane, key, `/model` entries and one agent per ticked model in `~/.claude/agents/`; `/huddle:<p>:remove` undoes them. `/huddle:<p>:models [add|remove|set <id>...]` lists the provider's models and sets which ones are ticked. Keys live in the OS keystore, entered through a one-time key page on `127.0.0.1` (Claude Code), `huddle provider <p>` (a terminal: masked prompt), `<P>_API_KEY` or `huddle provider <p> key` reading hidden stdin. A key the provider refuses is never stored. Setup links `~/.local/bin/huddle` to the binary.
- Delegation runs a table-driven harness in the caller's folder or the folder `--dir` names; huddle makes no worktree. Each job's record is `job.toml` under `~/.local/state/huddle/jobs/<repo-slug>/<id>/`. `/huddle:run` waits by default, `--background` returns; `/huddle:status` finds dead drivers; `/huddle:result <id> [--diff] [--accept [--no-commit]] [--return "<feedback>"]` decides; `/huddle:cancel <id>` stops it.
- `panic=abort`, Rust stable, reproducible flags are not a goal; CI enforces a 12 MB binary limit (`release/size-limit`) that never rises just to pass.

## Code rules

- Rust, statically typed everywhere; a concrete error enum per crate. No `unwrap`, `expect` or `panic!` in non-test code, and none on the router's or daemon's request paths. Expected failures are values.
- No process-wide mutable state; `Env` and `Paths` are built once in `main` and passed down: nothing below `main` reads `std::env`.
- No blocking call on an async task.
- Functional core, imperative shell: decisions are unit-tested with fakes; adapters do only I/O and are tested against real files, processes and temp directories.
- A hook never blocks a session: it exits 0 on any failure and stays silent when it has nothing to say.
- Plug and play: never ask a user to export a variable, edit a config or run a setup step beyond `/huddle:setup`.
- Keys live in the OS keystore, never in chat or in files the tests do not own.
- Tests are hermetic: `HOME`, `CLAUDE_CONFIG_DIR` and the `XDG_*` directories point at temp dirs from `huddle-testkit`; tests never touch the real `~/.claude`, `~/.agents` or `~/.config`, never port 4835, and never a process they did not start. Real upstreams are in-process fakes.
- Every incident is a case in `docs/INCIDENTS.md`: cause, guard test, rule. A new incident adds its section and its guard in the same change.
- macOS and Linux only; Windows users run huddle inside WSL, with the Linux binary.

## Writing code

1. **Simple first.** Write the smallest design that solves today's problem. No abstraction, option or layer until a second real use needs it; three similar lines beat a premature helper.
2. **High cohesion, low coupling.** A crate does one job and owns its data. Crates talk through small, explicit interfaces, never through each other's internals or shared globals.
3. **Everything statically typed.** Structs for data, small traits declared by the consumer; JSON is decoded into types at the edge and checked there.
4. **Good design, kept honest.** Clear boundaries, dependencies that point inward, names that say what a thing is. A pattern earns its place by removing code or a class of bugs, not by being a pattern.

## Tests

1. **TDD.** Write the failing test first, watch it fail, make it pass, then refactor. A bug fix starts with the test that shows the bug.
2. **E2E for every user-facing path.** Unit tests prove the parts; an e2e in `crates/huddle/tests/` against the real binary proves the path a user takes works as a whole.
3. **CI runs every test.** A test that runs on one machine only does not count. `mise run check` runs the gates locally; `.github/workflows/ci.yml` runs them on every push.
4. **No test is ignored.** A timing budget is compiled for the release build only (`#[cfg(not(debug_assertions))]`) and runs in `mise run test:timing`; `huddle-testkit`'s `no_ignored_tests` fails on any `#[ignore`.

## Agent files

Everything an agent writes stays under `.agents/`, in the gitignored folders below, and nowhere else in the repo,
so none of it can reach git:

| Folder | What goes there |
|---|---|
| `.agents/scratch/` | notes, plans, drafts, logs, build caches, downloads |
| `.agents/secrets/` | keys and tokens a test run needs (mode 0600); docs name them, never print them |
| `.agents/tickets/` | the board and the tickets agents work from |
| `.agents/worktrees/` | one git worktree per ticket |

Only `.agents/skills/` is committed. Never write working files into the source tree, `/tmp` or the home
directory, and never pass a secret on a command line.

## Comments and docs

- Present tense, describing the code as it is. No history, no "used to", no earlier designs.
- Comment only the non-obvious why (a constraint, a protocol rule, a security reason).
- README and the plugin's skill text change in the same commit as the behaviour.

## Writing

Applies to docs, command and skill text, CLI output, commit messages and replies.

- Lead with the action or the answer; number steps that happen in order.
- Short sentences, plain words, specific numbers.
- No AI jargon ("seamless", "robust", "leverage", "comprehensive", "powerful", "delve", "unlock", "empower",
  "elevate", "streamline", "cutting-edge", "game-changer"). No emojis. No preamble or sign-off.

## Commits and pull requests

**Hard rule: no AI attribution, ever.** No `Co-authored-by` trailer, no "Generated with" line, no session link, no AI
author or committer, in commits, pull requests, tags or release notes. `.claude/settings.json` turns Claude Code's
attribution off; `cargo run -q -p huddle-testkit --bin huddle-check-attribution` runs in CI on every push.

- One line, Conventional Commits: `<type>(<scope>): <message>`. No body, no co-author, no AI jargon, no emojis. Types:
  `init`, `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `build`, `ci`, `chore`. Scopes: `huddle`, `core`,
  `plugin`, `repo`. Imperative, lowercase start, no trailing period, no body.
- Signed (`git commit -S`), as Raouf. Stage files by name; never `git commit -a` or `git add .`.
- Never commit secrets: the gitleaks pre-commit hook guards each commit and CI scans the whole history.

## CI

`.github/workflows/ci.yml`: repository rules (gitleaks, attribution, actionlint, plugin validation), the Rust gates (fmt, clippy, tests on Linux and macOS, cross builds for four targets, the 12 MB size guard), and the gate `All checks passed`. Every job is capped at 10 minutes. Reproduce failures locally; re-run only the failed jobs.

## Releases

- No release and no tag without Raouf's yes. While none exists, `/huddle:setup` builds from the marketplace checkout with `cargo`.
- A pushed tag `v<VERSION>` (root `VERSION` file) runs `release.yml`: four static-binary assets `huddle-<os>-<arch>` and `SHA256SUMS`.
- `plugin/dist/run` carries the version it downloads; it equals `VERSION`.
- `plugin/.claude-plugin/plugin.json` and the `huddle` entry of `.claude-plugin/marketplace.json` carry `"version"`, equal to `VERSION`; `mise run pins:check` fails when any of the three differs. The release commit bumps `VERSION`, `plugin/dist/run`, `plugin.json` and the marketplace entry together.
