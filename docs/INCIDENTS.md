# Incidents

Each incident, its cause, and the test that now stops it. A guard named here must exist:
`crates/huddle/tests/docs_guards.rs:every_guard_an_incident_names_exists` checks.

## 2026-10-17, a worker rewrote the owner's Claude Code config

- **What happened:** a worker ran `export HOME=$T CLAUDE_CONFIG_DIR="$HOME/.claude"` on one line; the shell
  expanded `$HOME` before the export took effect, so a plugin command changed the real `~/.claude`.
- **Cause:** the shell expands `$HOME` on the same command line before `export` sets it.
- **Guard:** crates/huddle-testkit/tests/temp_home.rs:owner_variables_never_reach_a_child,
  crates/huddle-testkit/tests/source_guard.rs:no_test_reaches_live_ports_or_the_process_environment
- **Rule:** every child process gets its environment from the test kit's temp home, with literal
  temp paths.

## 2026-10-20, tests retired the live zai router twice

- **What happened:** a test binary started a router with the real HOME, and that process took the
  live router over; workers got HTTP 400.
- **Cause:** an unsandboxed test binary became a daemon that replaced the owner's router.
- **Guard:** crates/huddle-daemon/src/start.rs:a_test_build_can_never_spawn_the_daemon,
  crates/huddle-daemon/src/start.rs:a_cargo_test_harness_path_is_recognised,
  crates/huddle-testkit/tests/temp_home.rs:a_child_runs_under_the_private_home_only
- **Rule:** a test binary never starts the daemon, and every test child runs under its own temp
  home.

## 2026-10-21, a test reached the live router's port

- **What happened:** tests named the port the owner's live router serves on.
- **Cause:** a literal port where a free port belongs.
- **Guard:** crates/huddle-testkit/tests/source_guard.rs:no_test_reaches_live_ports_or_the_process_environment,
  crates/huddle-testkit/tests/temp_home.rs:parallel_callers_never_get_the_same_port
- **Rule:** tests bind an ephemeral port or lease one from the test kit, never a literal the live
  router may hold.

## 2026-10-21, an isolated run wrote the owner's config

- **What happened:** a run with a temp HOME but no isolated state root wrote its state into the
  real user's config directories.
- **Cause:** the state and XDG variables outrank HOME, and the run left them unset.
- **Guard:** crates/huddle-testkit/tests/temp_home.rs:every_state_variable_points_inside_the_home
- **Rule:** isolation sets HOME, CLAUDE_CONFIG_DIR and every XDG_* variable to the
  temp home, and the kit checks every one of them.

## 2026-10-21, a script signalled 76 of the owner's processes

- **What happened:** `pgrep -f <pattern> -n` took `-n` as a second pattern on macOS, matched every process with
  `-n` in its arguments, and the script sent SIGTERM to all of them.
- **Cause:** macOS `pgrep -f` reads a second argument as another pattern, so `-n` matched far more than the
  script's own children.
- **Guard:** crates/huddle-testkit/tests/guard.rs:a_process_left_running_is_killed_and_fails_the_run
- **Rule:** a test signals only processes it started; anything a run leaves under its temp root is
  killed by the guard and fails the run.

## 2026-10-21, the router started twice, and remove left our proxy values

- **What happened:** a start compared a symlinked path with a resolved one and started a second
  router; removal recorded the setup's own CA and NO_PROXY values as the user's.
- **Cause:** the ownership check compared the path as typed, and removal treated the setup's own
  values as the user's.
- **Guard:** crates/huddle-daemon/tests/start_update.rs:same_binary_compares_resolved_files,
  crates/huddle-setup/tests/settings_undo.rs:a_foreign_proxy_set_after_the_patch_is_left_alone,
  crates/huddle-setup/tests/settings_undo.rs:undo_restores_an_unusually_formatted_file_byte_for_byte,
  crates/huddle-setup/tests/settings_undo.rs:s68_undo_keeps_a_symlinked_settings_file_a_link,
  crates/huddle-setup/tests/settings_undo.rs:s77_undo_empties_a_created_file_behind_a_link
- **Rule:** ownership compares resolved files, and remove takes out only the values we wrote.

## 2026-10-21, a router routed claude traffic through another router

- **What happened:** every `claude-*` request through the router failed for six hours, answered with 502s, and
  nothing said why.
- **Cause:** the daemon's `HTTPS_PROXY` and `HTTP_PROXY` named another router, one on a port that
  was not the known one, so the daemon tunnelled its claude traffic through it; a failing
  Anthropic path raised no event.
- **Guard:** crates/huddle-daemon/src/nochain.rs:a_loopback_proxy_answering_our_health_name_is_dropped,
  crates/huddle-daemon/src/nochain.rs:the_canonical_address_and_our_own_port_are_routers,
  crates/huddle-router/tests/upstream_proxy.rs:a_proxy_naming_huddle_router_is_no_proxy,
  crates/huddle-router/tests/dispatch.rs:a_streak_raises_once_and_recovers_once
- **Rule:** a daemon drops a proxy that answers a router health path and goes direct; a proxy that
  is no router is kept. A failing Anthropic path raises one event within a minute and recovers on
  the first success.

## 2026-10-25, a healthy router had no pid to show

- **What happened:** a caller saw the daemon answer its health path, read `run/router.toml` and
  found no file. It passed on every rerun alone.
- **Cause:** the daemon served its listener before its record landed, so under load a caller could
  see it healthy before the record existed. `router start` and `router status` read the pid the
  same way.
- **Guard:** crates/huddle-daemon/tests/serve_loop.rs:the_record_lands_before_the_first_health_answer_and_goes_on_stop
- **Rule:** the record lands before the first health answer, so a router seen healthy always has a
  pid to show.

## 2026-10-26, a deploy found no router to hand over from

- **What happened:** a deploy's takeover found no handover socket at the run path, because the old
  daemon's stop removed the path that was by then the taker's socket.
- **Cause:** a daemon that hands over retires its socket file, and its stop removed the same path a
  second time.
- **Guard:** crates/huddle-daemon/src/handover.rs:a_stale_socket_file_is_cleared_before_the_listen,
  crates/huddle-daemon/src/handover.rs:two_takers_race_and_only_one_gets_the_socket
- **Rule:** a stale socket file is cleared once, before the listen, and retirement never happens
  twice.

## 2026-10-27, two test binaries leased the same port

- **What happened:** a test failed because another binary's child answered on the port it had
  leased: the lease lived in one map per test binary, and the suite runs package binaries in
  parallel.
- **Cause:** a per-process lease under parallel test binaries.
- **Guard:** crates/huddle-testkit/tests/temp_home.rs:a_stale_lease_is_taken_over_and_a_live_one_is_skipped,
  crates/huddle-testkit/tests/temp_home.rs:a_listener_holds_its_port_from_the_moment_it_is_learned
- **Rule:** a leased port is held by a listener from the moment it is learned, a stale lease is
  taken over and a live one is skipped.

## 2026-10-27, a handover on a busy machine refused dials

- **What happened:** under five parallel build jobs the takeover saw refused dials.
- **Cause:** the taker ran its setup before it served, while the old daemon had closed its copy of
  the port.
- **Guard:** crates/huddle-daemon/tests/serve_loop.rs:a_port_is_held_while_the_backlog_absorbs_many_dials_before_any_answer,
  crates/huddle-daemon/src/handover.rs:a_takeover_receives_a_listener_that_really_serves
- **Rule:** the listening port is bound with a backlog that absorbs dials before any answer, so a
  start under load refuses no dial.

## 2026-11-01, e2e runs left their routers running

- **What happened:** router processes from one worktree's test runs ran for days and loaded the
  machine, so later gates went flaky.
- **Cause:** a killed run never reached its teardown, and nothing swept the run's folder for
  processes still under it.
- **Guard:** crates/huddle-testkit/tests/guard.rs:a_process_left_running_is_killed_and_fails_the_run,
  crates/huddle-testkit/tests/guard.rs:a_dead_runs_folder_is_swept_and_a_live_one_is_left_alone
- **Rule:** a run ends with the processes it started stopped; the guard kills anything left under
  the run's temp root, sweeps a dead run's folder and fails a run that leaves a process behind.

## 2026-11-02, the session-start files were half-written on a busy disk

- **What happened:** under four processes writing and syncing files, a session start left some of
  the managed agent files missing and a stray temp file beside each of them.
- **Cause:** every file cost its syncs, the hook's budget ended mid-write, and the process exited
  in the middle of a write; nothing removed the half-written file.
- **Guard:** crates/huddle-setup/tests/agent_files.rs:sync_writes_one_file_per_family_and_second_run_changes_nothing,
  crates/huddle-setup/tests/agent_files.rs:an_empty_file_is_written_again_and_a_managed_stale_file_is_removed,
  crates/huddle-setup/tests/agent_files.rs:a_users_file_with_a_wanted_name_stays_untouched,
  crates/huddle-config/tests/paths.rs:an_atomic_write_replaces_the_file_with_the_mode_and_leaves_no_temp,
  crates/huddle-config/tests/paths.rs:leftover_temp_names_of_a_dead_process_never_block_a_write
- **Rule:** a file the session start regenerates is written through an atomic rename; the next run
  writes an empty managed file again, removes a stale managed one and leaves the user's files alone.

## 2026-11-10, a test's child process outlived the suite on Linux

- **What happened:** the Linux test job passed every test, then failed: the suite guard found a
  `sleep` started by a test still running after the run.
- **Cause:** the guard matched a process only when its ps line named the run directory followed by
  `/`; a child that names it only as `TMPDIR=<dir>` in its environment was never seen, so a loop
  script was killed and its children were left alive. Linux shows a process's environment in ps;
  macOS hides it for system binaries, so only Linux showed the leak.
- **Guard:** crates/huddle-testkit/tests/guard.rs:a_loop_that_keeps_forking_leaves_no_process_behind
- **Rule:** the guard matches the run directory as a whole path, and looks again after every kill
  until a look finds no process of the run.

## 2026-11-10, a test script was busy at exec on Linux

- **What happened:** a fake harness script failed to start with "Text file busy" (ETXTBSY) on the
  Linux test job.
- **Cause:** the test process wrote the script itself; another test thread forked while the write
  was open, and the forked child held the write handle until it exec'd, so the exec of the script
  failed. Renaming the file afterwards keeps the same file, so it does not help.
- **Guard:** crates/huddle-testkit/tests/script.rs:a_script_runs_right_after_its_write_while_other_threads_fork
- **Rule:** a test writes a file it will execute through huddle_testkit::script::write_executable,
  which writes it from a child process, so the test process never holds a write handle on it.

## 2026-11-11, intercepted model requests wrote no route events

- **What happened:** `huddle provider <p> usage` and the events file showed a handful of requests
  while router.log listed thousands: 2361 model requests, 4 events.
- **Cause:** the request context and the event sink were put on a request only in the plain-HTTP
  handler. Claude Code's traffic arrives through CONNECT and is decrypted, and that path built the
  request without either, so every Anthropic and provider-lane model request skipped its event.
- **Guard:** crates/huddle-router/tests/connect_decrypt.rs:t5_decrypted_model_requests_reach_the_history
- **Rule:** a model request carries its context and the event sink from the moment it arrives,
  whichever way it arrived.

## 2026-11-12, provider setup said it could not reach a provider that answered

- **What happened:** `/huddle:zai:setup` printed "could not reach Z.ai GLM to check the key" while Z.ai
  was reachable and answered every request.
- **Cause:** the key check folded every status other than 2xx, 401, 402, 403 and 429 into the same
  verdict as a network failure, and the report printed "could not reach" for both. The status the
  provider sent was lost.
- **Guard:** crates/huddle/tests/provider_setup_word.rs:k10_an_unexpected_status_is_named_in_the_report
- **Rule:** a check that got an answer reports what the answer was; "could not reach" means no
  answer came back.

## 2026-11-12, the Anthropic path failed for seven minutes and the log could not say where

- **What happened:** from 15:34Z to 15:41Z every request from the router to `api.anthropic.com` failed with
  `ETIMEDOUT` after about 16.3 s, and it recovered by itself within seconds of the user running
  `huddle setup`. At 15:49Z the router was replaced by a new one with nothing in the log saying why.
- **Cause:** unknown at the time. The failure lines carried only a code, so DNS, connect, TLS and
  waiting for the answer looked the same, and no line named the peer, the start reason or the exit reason.
- **Guard:** crates/huddle-router/tests/k16_failure_logs.rs and crates/huddle-daemon/tests/k16_lifecycle.rs
  (the phase and peer on a failed line, the failing and recovered lines, the probe, the start, handover
  and exit lines); crates/huddle/tests/k16_prompt_hook_log.rs (the hook's reason for a restart).
  crates/huddle/tests/s1_supervisor.rs (a killed router worker is back on the same socket within a second,
  with its exit named in the log).
- **Rule:** a failure line names where it failed, and a router names who started it and why it ended; a router
  that dies is restarted by its parent on the same socket.

## 2026-11-12, test runs left routers and key page helpers running

- **What happened:** after repeated test runs the machine's load went past 300: test routers and
  key page helpers were still running long after their tests ended.
- **Cause:** a test home started a router or a key page helper and nothing stopped it when the
  test ended or failed.
- **Guard:** crates/huddle/tests/k8_key_page.rs:k8_a_test_home_stops_the_helper_it_started stops
  the helpers; no guard yet stops a router with its test.
- **Rule:** a test home stops every process it started when it is dropped.

## 2026-11-12, the prompt hook started a second router next to a busy one

- **What happened:** under load the hook's 50 ms probe missed a live router, the hook ran `router start`,
  and the start spawned a second `router serve` that the singleton lock refused. The logs held a
  restart line and a refused serve for a router that never stopped.
- **Cause:** a missed probe was read as a dead router, and nothing checked the router lock before the spawn.
- **Guard:** crates/huddle/tests/prompt_probe.rs:b2_a_held_lock_means_no_second_router and
  b2_a_free_lock_still_starts_the_router; crates/huddle-daemon/tests/start_probe.rs:b2_a_start_that_loses_the_lock_waits_for_the_winner
- **Rule:** a slow answer is not a dead router: nothing spawns while the router lock is held.

## 2026-11-13, every session start removed the providers

- **What happened:** after `/huddle:zai:setup` the next Claude Code session emptied `providers.toml`,
  deleted the zai key from the Keychain and removed the zai agents; setup then asked for the key again.
- **Cause:** the SessionStart hook still removed each enabled provider whose own provider plugin was
  not installed. Since 0.0.6 the providers live in the huddle plugin, so no provider plugin exists and
  every session start removed every provider.
- **Guard:** crates/huddle/tests/session_providers.rs:a_session_start_keeps_a_provider_set_up_inside_huddle
- **Rule:** only `/huddle:<p>:remove` turns a provider off; a hook never removes one.

## 2026-11-13, every key check got HTTP 400 from Z.ai

- **What happened:** `/huddle:zai:setup` reported "Z.ai GLM answered HTTP 400 to the key check" for a key
  that works; the same request from another client got 200.
- **Cause:** the key check built its HTTP/1.1 request without a `Host` header, and Z.ai's gateway refuses
  such a request with 400. The test fakes answered it anyway. A refused key also read as 400, so no key
  was ever checked.
- **Guard:** crates/huddle-router/tests/keycheck.rs:the_check_sends_the_host_it_asks
- **Rule:** every request huddle builds itself names its `Host`.

## 2026-11-13, a provider test called the real Z.ai

- **What happened:** after the key check started sending `Host`, `provider_remove.rs` failed with "Z.ai GLM
  refused the stored key": the test's fake key had gone to the real `api.z.ai`.
- **Cause:** the test ran `huddle provider zai setup` without a fake upstream, and nothing stopped a test
  from reaching a real provider. Z.ai's 400 to the old check had hidden it.
- **Guard:** crates/huddle-testkit/tests/temp_home.rs:a_test_home_points_every_provider_at_a_closed_local_port
- **Rule:** a test home points every provider at a closed local port; a test that needs an answer brings
  its own fake.

## 2026-11-13, the leak guard failed about 3 of 5 full runs

- **What happened:** every test passed, then `huddle-test-guard` reported "the suite left 1 entries in
  TMPDIR" (one `h<hex>` temp home); each crate alone was clean.
- **Cause:** a temp home's drop stopped only the router and the key page helpers it knew by record. Any
  other child still running under the home kept writing, recreated folders after the removal, and the
  drop gave up after 20 tries.
- **Guard:** crates/huddle-testkit/tests/temp_home.rs:t1_a_late_writer_cannot_recreate_a_dropped_home
- **Rule:** a temp home's drop stops every process whose command line or environment names the home
  before it removes the folder.

## 2026-11-13, status said "not running" while the router restarted its worker

- **What happened:** right after a worker was killed, `huddle router status --json` answered
  `{"running":false}` and `s2_status_names_both_pids_and_restarts` failed 3 of 3 alone.
- **Cause:** status trusted only the health probe (300 ms). While the new worker boots the parent holds the
  socket but nothing answers, so a live, supervised router read as stopped.
- **Guard:** crates/huddle/tests/s2_router_words.rs:t4_status_names_the_new_worker_after_a_restart
- **Rule:** a live parent with a worker record is "restarting", never "not running"; a test that reads the
  new worker waits for it to answer, with a bound.

## 2026-11-13, a `git` process held the router's listening socket

- **What happened:** `lsof -iTCP:4835 -sTCP:LISTEN` listed a `git` process next to the router; a child that
  outlived the router kept the port busy.
- **Cause:** a router that took over the socket in an update handover received it through SCM_RIGHTS, which
  delivers the descriptor without close-on-exec. Every process that router then started (`git`, `ps`)
  inherited the listener.
- **Guard:** crates/huddle-daemon/src/handover.rs:e2_spawned_child_holds_no_router_socket
- **Rule:** a descriptor received over a socket is marked close-on-exec at receipt; only the supervisor's
  spawn of its worker passes the listener on, on descriptor 3.

## 2026-11-13, the old router stayed alive after the 0.0.7 update handover

- **What happened:** the 0.0.6 router logged `handed over to pid 38665; draining` and was still alive 9
  minutes later with one open connection and its listening socket.
- **Cause:** the drain waited only for CONNECT tunnels. A dashboard live feed, an idle keep-alive
  connection or a quiet blind tunnel never ended on its own, and the old process kept the handover socket
  and its listener until the 10-minute budget ran out.
- **Guard:** crates/huddle-daemon/tests/e1_handover_exit.rs:e1_old_router_exits_after_handover_with_an_idle_connection
- **Rule:** a handover releases the listening socket at once, closes idle connections and open feeds,
  lets a request in flight finish, and ends at the drain limit with one log line.
## 2026-11-14, a port lease test failed in a full run while other runs shared the machine

- **What happened:** `a_stale_lease_is_taken_over_and_a_live_one_is_skipped` failed once in a full guarded
  run with "no free port in 22437-22437" and passed alone. Other workers' suites were running at the time.
- **Cause:** the suite guard gives each run a private `TMPDIR`, and the port leases lived inside it. Two
  guarded runs at once leased from different folders, so both could hold the same port.
- **Guard:** crates/huddle-testkit/tests/guard.rs:e4_every_run_leases_ports_from_one_shared_folder
- **Rule:** port leases live in one folder outside every run's `TMPDIR`; the guard names it in
  `HUDDLE_PORT_LEASES`.

## 2026-11-14, the restart test read the log a moment before the supervisor wrote it

- **What happened:** `s1_a_killed_worker_is_back_within_a_second` failed 5 of 7 rounds beside a full run:
  the log did not yet hold "worker exited (signal 9)".
- **Cause:** the supervisor writes the worker record, then the restart line; the test waited for the
  record and read the log at once.
- **Guard:** crates/huddle/tests/s1_supervisor.rs:s1_a_killed_worker_is_back_within_a_second
- **Rule:** a test that asserts on a log line waits for that line, with a bound.

## 2026-11-15, the history fill recreated a removed home

- **What happened:** after a test removed its temp home, the folder came back with an empty `huddle.db`
  inside it, and a Linux CI run named the leftover as a leaked temp home.
- **Cause:** the fill ran detached from the process that started it, checked that the database existed,
  then called `History::open`, which creates the folder. A home removed between the check and the open was
  made again.
- **Guard:** crates/huddle-daemon/tests/l16_fill_keeps_removed_home.rs:l16_a_fill_never_recreates_a_removed_home,
  crates/huddle-daemon/tests/l16_fill_keeps_removed_home.rs:l16_opening_an_existing_database_never_creates_a_folder_or_file
- **Rule:** the fill opens the database with `History::open_existing`, which creates no folder and no file.

## 2026-11-15, the history fill held whole session logs in memory

- **What happened:** with a dashboard open, the worker's resident size went from 7 MB to 139 MB during one
  fill over 300 MB of session logs, and the owner saw a 476 MB router.
- **Cause:** the fill read each session log whole into a string and kept every request id it parsed, then
  read every log again on the next tick.
- **Guard:** crates/huddle-sessions/tests/l16_fill_memory.rs:l16_a_fill_over_a_large_log_holds_one_line_not_the_file,
  crates/huddle-sessions/tests/t5_usage_for.rs:l17_a_second_tick_reads_only_the_appended_bytes
- **Rule:** the fill reads a log one line at a time, keeps only the ids it was asked for, reads only the
  bytes appended since its last tick, and stops asking for an id after an hour.

## 2026-11-15, ten 90-day history calls at once took the router from 40 MB to 151 MB

- **What happened:** ten 90-day `by=session` history calls at once took the router's resident size from
  40 MB to 151 MB.
- **Cause:** every call over 6 hours or more read its range in up to 4 slices, each on a new thread and a
  new read connection with its own page cache, and nothing bounded how many calls did so at once: ten
  calls ran 40 scans side by side.
- **Guard:** crates/huddle-history/src/scan.rs:p13_concurrent_long_calls_queue_for_scan_threads,
  crates/huddle-history/src/scan.rs:p13_a_ninety_day_call_reads_on_four_connections_and_a_seven_day_call_on_one,
  crates/huddle-history/src/scan.rs:p13_a_long_range_over_few_rows_reads_on_one_connection,
  crates/huddle-history/tests/l26_flat_memory.rs:l26_one_90_day_call_stays_under_six_mib,
  crates/huddle-history/tests/l26_flat_memory.rs:l26_ten_90_day_calls_in_a_row_stay_flat,
  crates/huddle-history/tests/l26_flat_memory.rs:x176_four_heavy_90_day_calls_at_once_stay_under_30_mib
- **Rule:** a history call runs on its caller's thread and connection, unless its range covers 30 days or
  more and about 200,000 rows or more. Such a range is read in 4 slices, each on a thread and a read
  connection (512 KiB page cache) that live only for the call and are joined before it returns. The
  process runs at most 4 scan threads, so concurrent long calls wait for each other instead of
  multiplying.

## 2026-11-15, a drain that hit its limit did not say what held it

- **What happened:** an update handover left the old router running for the full 10 minutes, and its log
  said nothing about what it waited for.
- **Cause:** the drain logged only that it ended, not the tunnels and connections open at its start or at
  its limit.
- **Guard:** crates/huddle-daemon/tests/e1_handover_exit.rs:l19_a_drain_logs_its_counts_at_the_start,
  crates/huddle-daemon/tests/e1_handover_exit.rs:l19_a_drain_that_hits_the_limit_names_what_stayed_open
- **Rule:** a drain logs what it waits for when it starts and what stayed open when it ends or is cut.
  A shorter drain budget is decided from that log.

## 2026-11-16, a request path could change the host an upstream request went to

- **What happened:** `OPTIONS *` with a provider model made the lane's upstream URL
  `http://127.0.0.1:9*/`, and the request reached a server on port 80. A path such as `@host` would turn
  the lane's base into the userinfo of another host, with the provider key attached.
- **Cause:** the upstream URL was the lane's base joined to the request's path as strings, so a path that
  did not start with `/` merged into the authority.
- **Guard:** crates/huddle-router/tests/l63_path_cannot_steer.rs:l63_no_request_target_reaches_another_host,
  crates/huddle-router/tests/l63_path_cannot_steer.rs:l63_a_refused_target_logs_one_line_without_the_target,
  crates/huddle-router/tests/l63_path_cannot_steer.rs:l63_a_refused_target_reads_no_key,
  crates/huddle-router/src/upstream.rs:l63_upstream_url_keeps_the_base_origin_or_refuses
- **Rule:** the upstream host comes from configuration, never from the request. A request path that does not
  start with a single `/`, or holds a backslash or a control character, is answered 400 before any key is
  read, and the built URL must keep the base's scheme, host and port.

## 2026-11-16, a test left a temp home behind on macOS CI

- **What happened:** CI run 43942772552 on `1b45a108` (macOS): every test passed, then the TMPDIR guard
  failed on one leftover home that held `.local/state`. The guard showed two levels only and named no test.
- **Cause:** a temp home's drop stopped its writers and retried the removal for half a second, then gave up
  silently. A writer that kept recreating the state folder past that budget on a loaded runner left the home.
  The leaking test was not reproduced: 30 runs each of the l58 files under 12 busy loops left nothing.
- **Guard:** crates/huddle-testkit/tests/l66_temp_home_leak.rs:l66_a_home_dropped_after_its_writer_ended_leaves_nothing,
  crates/huddle-testkit/tests/l66_temp_home_leak.rs:l66_a_home_records_the_name_of_its_test,
  crates/huddle-testkit/tests/l66_temp_home_leak.rs:l66_the_guard_names_the_test_and_what_is_inside
- **Rule:** a temp home's drop looks for writers and removes the home again until it stays gone, for up to
  15 seconds; a test ends its own writers before it drops its home. Each home names its test in `.test-name`, and the guard prints that name, every path inside a
  leftover and the first line of its logs.

## 2026-11-16, an in-process handover test left a temp home behind on Linux CI

- **What happened:** CI run 43955269585 on `1af07db1` (Linux): every test passed, then the TMPDIR guard
  failed on two leftover homes that each held only `.local/state/huddle/run/router.lock`.
- **Cause:** an in-process handover test dropped its temp home before its runtime. The runtime's drop then
  joined the takeover's lock wait, whose next try created the lock folder and file again inside the dropped home.
  No process wrote it, so the home's check for running processes could not see it.
- **Guard:** crates/huddle-daemon/tests/e1_handover_exit.rs:l68_a_router_started_just_before_the_drop_leaves_nothing,
  crates/huddle-testkit/tests/guard.rs:l68_the_guard_names_the_test_of_a_home_made_again_after_its_drop,
  crates/huddle-testkit/tests/guard.rs:l68_the_ledger_alone_is_not_a_leftover,
  crates/huddle-testkit/tests/guard.rs:l68_a_home_is_recorded_in_the_ledger_only_under_a_guard
- **Rule:** an in-process router test drops its temp home only after its runtime.

## 2026-11-16, uninstall left the CA key on disk on macOS CI

- **What happened:** CI run 43955269585 on `1af07db1` (macOS): `h1_uninstall_leaves_nothing` found
  `ca/huddle-ca.pem` and `ca/huddle-ca-key.pem` in `.local/share/huddle` after `huddle uninstall` exited 0.
  The test took 14.5 s.
- **Cause:** `huddle router stop` gave up after 10 s while the supervisor it signalled may take 20 s to end
  its worker, so uninstall kept the data folder ("huddle-router is still running"). The same word called a
  router "not running" when the router held its lock but did not answer (frozen, or still coming up) or when
  an old router still drained after a handover, and uninstall then erased the folders around a live router.
  A hook that read the install ledger just before the uninstall could also start a router after the stop
  had looked; that router recreated the state folder and, on its first CONNECT, the CA key.
- **Guard:** crates/huddle/tests/uninstall_word.rs:l67_uninstall_is_final_while_a_router_is_starting,
  crates/huddle/tests/uninstall_word.rs:l67_a_router_started_after_uninstall_writes_nothing,
  crates/huddle-daemon/src/stop.rs:l67_a_held_lock_with_no_proven_pid_waits_then_gives_up_never_not_running,
  crates/huddle-daemon/src/stop.rs:l67_after_a_handover_the_taker_and_then_the_draining_holder_are_signalled,
  crates/huddle-daemon/src/stop.rs:l67_a_reused_record_pid_with_another_holder_is_never_signalled,
  crates/huddle-daemon/src/singleton.rs:l67_a_held_lock_that_names_no_live_token_proves_nobody,
  crates/huddle-daemon/tests/l67_install_mark.rs:l67_a_router_without_the_install_mark_leaves_nothing_after_taking_the_lock,
  crates/huddle-daemon/tests/l67_install_mark.rs:l73_a_router_without_the_mark_leaves_before_it_binds_or_logs,
  crates/huddle/tests/uninstall_word.rs:l73_stop_never_signals_an_unproven_pid,
  crates/huddle/tests/uninstall_word.rs:l73_stop_ends_when_a_start_time_cannot_be_read,
  crates/huddle-daemon/src/stop.rs:l73_the_overall_deadline_gives_up_whatever_the_look_says,
  crates/huddle-daemon/src/stop.rs:l73_nothing_left_ends_the_word_only_on_a_second_look
- **Rule:** uninstall removes the install mark first, and a router without the mark writes nothing.
  `huddle router stop` returns 0 or 6 only when no process of this install holds the router lock or answers
  on its port; it signals only a pid the record (answering on the port) or the lock file (pid and start
  token of a live process) proves, and exits 1 when it cannot prove one. Both proofs are a pid with the start
  time of the live process, so a reused pid is never signalled; the word ends within 44 s and confirms
  "nothing left" with a second look; a router started with a missing install mark binds, logs and makes
  nothing.
- **Later, a free lock named its last holder:** the unit gate on `feat/next` saw
  `l67_a_held_lock_proves_its_holder_by_pid_and_start_token` read `Some(65534)`, the test's own pid, after
  the guard was dropped. Two paths kept a released lock looking held: a child that another thread forked
  carried a copy of the lock's descriptor until it exec'd, and a probe's own instant hold made a free lock
  look held to a second reader, who then read the last holder's lines. The guard now empties the lock
  file and unlocks it before it closes. Guard:
  crates/huddle-daemon/src/singleton.rs:l74_a_free_lock_names_no_holder. Rule: a lock file names a holder
  only while that holder keeps the lock.

## 2026-11-18, the sidebar counted a cancelled request as a failure

- **What happened:** the sidebar's Errors badge showed 2 while the Errors page showed 1: `failed_15m`
  counted every non-200 as a failure, and the live Errors list filtered on `status !== 200`, so the 499
  the user chose to stop sat in both. A session's totals also kept rows from outside the 15 minute
  window the other live counts use, so its number grew past what the pages' window showed.
- **Cause:** one rule — what counts as an error — lived in three places, and only two of them knew 499
  is a cancel, not a failure; the session loop sat outside the window check that guards the other counts.
- **Guard:** crates/huddle-dashboard/tests/x9_cancelled_is_not_failed.rs:x9_failed_15m_leaves_out_a_cancelled_request,
  crates/huddle-dashboard/tests/x9_cancelled_is_not_failed.rs:x9_by_session_counts_only_the_window,
  crates/huddle-dashboard/tests/dashboard_page.rs:x9_error_rows_leave_out_cancelled,
  crates/huddle-dashboard/tests/k2_state_slim.rs:k2_client_left_count_matches_recent
- **Rule:** the error rule (400 or more, not 499) lives in one place per side — the server's `is_error`
  and the page's `isErr` — and every count a page derives from the ring uses the same 15 minute window.

## 2026-11-18, a dead job's "Ran for" counted forever

- **What happened:** the Jobs page showed a live "Ran for" counter on a job whose driver was gone:
  the driver died without closing its attempt, the overview row had no end time, and the page's
  counter only stops when an end time is present.
- **Cause:** the overview read only (by design, so it never sweeps), so a dead row kept
  `ended_ms: null` while its state already said `dead` — the end time the page needed was on the
  record, in `updated_at`.
- **Guard:** crates/huddle-jobs/tests/overview.rs:x10_a_dead_job_ends_at_its_last_update
- **Rule:** a `dead` row ends at the job record's last update (`updated_at`) unless an attempt
  recorded a real end; a running or queued job with a live driver carries no end time.

## 2026-11-18, a job with zero changed files showed the unknown dash

- **What happened:** the Jobs page's Changes cell rendered `—` for a job whose diff was known to
  be empty, the same dash a job with no recorded diff shows, so "0 files" and "we don't know"
  looked identical.
- **Cause:** the cell tested the file count for truthiness (`j.files?`), and in JavaScript `0` is
  falsy, so the count that means "none" took the unknown branch.
- **Guard:** crates/huddle-dashboard/tests/dashboard_page.rs:x28_zero_files_is_not_unknown
- **Rule:** a count cell branches on presence (`!= null`), never on truthiness; `null` alone
  means unknown.

## 2026-11-18, finished jobs lost their change count

- **What happened:** the Jobs page printed a dash for the changes of a completed, accepted or cancelled
  job whose folder had changes.
- **Cause:** the change size was computed from the folder's live diff and only for running and
  awaiting-review jobs; after accept or cancel the folder may change, so the number could not be
  recomputed, and the record held no copy.
- **Guard:** crates/huddle-jobs/tests/overview.rs:x27_a_finished_row_carries_the_stored_change_count,
  crates/huddle-jobs/tests/model.rs:x27_a_record_without_a_change_field_still_reads,
  crates/huddle-jobs/tests/driver.rs:x27_a_driven_job_stores_its_change_count
- **Rule:** an attempt that ends stores its change size in the job record; a finished row reads that
  copy, and an unreadable diff stores no count rather than zero.

## 2026-11-18, a wrapper that could not find its tool was read as a broken harness

- **What happened:** a wrapper on PATH that answers `--version` with "command not found" (exit 127) was
  reported as a harness that "fails to start", and a job could start a binary the check called absent.
- **Cause:** resolution took the first PATH match without asking whether it answers, the version probe
  dropped the exit code and stderr, and a job resolved the binary on its own.
- **Guard:** crates/huddle-procs/tests/run_tool.rs:x1_probe_tells_ran_failed_not_started_and_timed_out,
  crates/huddle-procs/tests/run_tool.rs:x1_a_timed_out_probe_kills_its_group,
  crates/huddle-harness/tests/locate.rs:x1_an_absent_candidate_is_skipped_in_either_folder_order,
  crates/huddle-harness/tests/locate.rs:x1_a_candidate_that_exits_3_is_broken_and_not_skipped,
  crates/huddle-harness/tests/check.rs:x1_report_states_and_reasons,
  crates/huddle-harness/tests/runner_text.rs:x1_a_job_never_starts_an_absent_binary,
  crates/huddle-jobs/tests/c1_preflight.rs:x1_not_installed_blocks_and_names_the_harness
- **Rule:** a candidate that cannot be started, or exits 127 on `--version`, is skipped for the next one;
  a candidate that starts and fails is broken, never skipped. The check and a job choose their binary
  through `locate`, so a job never starts a harness the check calls not installed.

## 2026-11-18, a black-holed address stalled every upstream dial

- **What happened:** the router log held 270 `CONNECT -> 502 error ETIMEDOUT phase=connect` lines. A first
  address that never answered cost the OS connect timeout, tens of seconds, before the next address was tried,
  and the line named neither the kind of target nor the address family.
- **Cause:** the upstream dial resolved with no deadline and connected to each address one after another with
  no deadline.
- **Guard:** crates/huddle-router/src/dial.rs:x4_a_black_hole_first_address_loses_to_the_second_in_under_a_second,
  crates/huddle-router/src/dial.rs:x4_an_attempt_that_never_connects_ends_at_its_deadline,
  crates/huddle-router/tests/x4_upstream_dial.rs:x4_a_request_answers_through_the_second_address,
  crates/huddle-router/tests/x4_upstream_dial.rs:x4_a_failed_dial_line_names_target_and_family,
  crates/huddle-router/src/connect.rs:x23_the_blind_dial_answers_through_the_second_non_local_address,
  crates/huddle-router/tests/x23_connect_dial.rs:x23_a_failed_blind_dial_line_names_target_and_family_not_the_host
- **Rule:** a dial resolves within 5 s and races its addresses (IPv6 first, a new attempt every 250 ms or at
  once when one fails, 5 s per attempt); a failed dial's line names `target` and `family`, never a host.
  A blind CONNECT dials the same way after dropping local addresses and logs `target=other`.

## 2026-11-18, Anthropic answers had no token counts

- **What happened:** 18.5% of Anthropic rows had no tokens, and every non-streamed haiku row did.
- **Cause:** the client's `accept-encoding` reached Anthropic, the answer came compressed, and only an
  uncompressed success is read for usage.
- **Guard:** crates/huddle-router/tests/x105_identity_to_anthropic.rs:x105_the_upstream_sees_identity_whatever_the_client_offered,
  crates/huddle-router/tests/x105_identity_to_anthropic.rs:x105_a_non_streamed_answer_yields_token_counts,
  crates/huddle-router/tests/x105_identity_to_anthropic.rs:x105_a_streamed_answer_still_yields_token_counts,
  crates/huddle-router/tests/x105_identity_to_anthropic.rs:x105_an_answer_that_arrives_compressed_anyway_passes_untouched
- **Rule:** the router always asks Anthropic for `identity`, whatever the client offered.

## 2026-11-18, a lane request cancelled before its answer head stayed in flight

- **What happened:** a client that left while the router waited for the provider's key, for its first
  byte or for the body of an error answer left a request in the dashboard's in-flight list for ever and
  wrote no history row.
- **Cause:** the lane created the watch that reports a cancelled request only once the provider's answer
  head had arrived. hyper drops the handler future when the client leaves, so a drop before that point
  fired nothing, and only the request's end removes it from the live state.
- **Guard:** crates/huddle-dashboard/tests/x3_lane_cancel.rs:x3_a_client_that_leaves_during_the_first_byte_wait_leaves_no_entry,
  crates/huddle-dashboard/tests/x3_lane_cancel.rs:x3_a_client_that_leaves_during_the_key_wait_leaves_no_entry,
  crates/huddle-dashboard/tests/x3_lane_cancel.rs:x3_a_client_that_leaves_during_error_judging_leaves_no_entry,
  crates/huddle-dashboard/tests/x3_lane_cancel.rs:x3_a_refused_lane_request_keeps_its_own_status
- **Rule:** a request's outcome watch exists from the first line of the handler, so a dropped future ends
  the request as a 499. A path that ends the request itself runs first; the watch then finds it gone.

## 2026-11-18, the Providers row and the Models page disagreed on the same window

- **What happened:** in the 15-minute range the Providers table said lane `zai` served 4,812 requests
  while the Models page said 311 for the same lane: the row mixed two windows under one label.
- **Cause:** the live branch of `laneNumbers` read the snapshot's lane stats, which count since the
  router started, while the Models page and the page's own latency buckets count the window.
- **Guard:** crates/huddle-dashboard/tests/x83_provider_counts_use_the_window.rs:x83_live_lane_counts_come_from_the_window_rows,
  crates/huddle-dashboard/tests/x83_provider_counts_use_the_window.rs:x83_live_lane_percentiles_are_not_since_start
- **Rule:** every number under a range label counts that range; a lane's live counts are summed from
  the window's model rows, and the since-start lane stats never show under a range label.

## 2026-11-18, the Router page showed a pass for a failing providers.toml

- **What happened:** the Router page replaced the daemon's `providers` check with a pass reading "Lanes
  serving requests now" whenever any lane was live, so an unreadable or empty `providers.toml` was shown
  as passing while lanes from an earlier read kept serving.
- **Cause:** the page upgraded the check from the live lane list instead of showing the daemon's verdict.
- **Guard:** crates/huddle-dashboard/tests/x89_router_check_is_not_overridden.rs:x89_a_failing_providers_check_stays_failing
- **Rule:** a page renders a check as the daemon reported it; live lanes may add detail to a pass, never
  upgrade a fail or warn.

## 2026-11-18, the Errors page said "No errors" over a chart showing an error rate

- **What happened:** in the 15 minute range the table said "No errors in last 15 minutes" while the chart
  under it drew an error rate ("Z.ai GLM 1 of 50"). The rows came from the router's ring, which holds 200
  requests, about 3 to 7 minutes of a busy router, so errors older than the ring never reached the table,
  while the chart read buckets built from samples that keep the whole 15 minutes, and the history load
  returned at once for that range.
- **Cause:** the page read two sources, the ring for the table and the history buckets for the chart, and
  skipped its history load entirely in the 15 minute range.
- **Guard:** crates/huddle-dashboard/tests/x76_errors_page_reads_one_source.rs:x76_errors_are_not_read_from_the_ring,
  crates/huddle-dashboard/tests/x76_errors_page_reads_one_source.rs:x76_the_chart_reads_the_same_history_as_the_table
- **Rule:** the Errors page reads the history database in every range: groups, chart and Recent come from
  the same rows, and the server's error rule (499 is a cancel) decides what an error is.

## 2026-11-18, the Overview cost card read $7.14 for a sum that left 21 requests out

- **What happened:** the Overview Cost card read "$7.14 API price" while 21 requests of the same
  15 minutes (`claude-fable-5-2` 20, `claude-haiku-4-5` 1) had no list price, and the card never
  said so. On Projects, project `huddle` over 7 days ($438.42 priced, `priced:false`) showed only
  "no price", hiding the priced part of its own sum.
- **Cause:** the server always sends a `cost_usd` number (0.0 for an unpriced model), and the card
  counted unpriced rows with `num(t.cost_usd)==null`, so the count was always 0. The shared cost
  cell keyed on `priced` alone: a partly priced group showed either the bare sum or "no price",
  never what the sum left out.
- **Guard:** crates/huddle-dashboard/tests/x74_partial_cost_says_so.rs:x74_overview_counts_unpriced_by_the_flag,
  crates/huddle-dashboard/tests/x74_partial_cost_says_so.rs:x74_a_partial_cost_cell_names_the_unpriced_count
- **Rule:** a cost that leaves out unpriced requests says so with the count from the row's
  `unpriced_n`; a group with nothing priced says "no price"; a missing price is never inferred
  from a zero cost.

## 2026-11-18, a harness was found through a wrapper folder on the starting terminal's PATH

- **What happened:** a router started from a terminal that puts a wrapper folder (`~/.paradev/bin`) first on
  `PATH` found a wrapper script named like the harness, or no harness, so the check, `huddle run` and the MCP
  `huddle_run` disagreed with the user's own shell.
- **Cause:** every harness lookup read `PATH` from the process that started it.
- **Guard:** crates/huddle-harness/tests/x22_search_path.rs:x22_the_real_binary_wins_over_a_wrapper_with_the_same_name,
  crates/huddle-dashboard/tests/x22_login_path_once.rs:x22_the_daemon_reads_the_login_shell_once
- **Rule:** harness lookup never trusts the starter's PATH alone: the login shell's folders come first,
  read once at start with a 3 s limit, and the wrapper folders are skipped.

## 2026-11-18, the 15 minute counts stopped at the 200-row ring

- **What happened:** the Errors badge, the Overview Errors card and the Sessions and Projects request
  columns undercounted on a busy router. Rows older than the ring's 200 requests, about 3 to 7 minutes of
  traffic, were missing from `failed_15m`, `cancelled_15m` and each session's requests, errors and tokens,
  while the 15 minute label promised the whole window.
- **Cause:** `recent_counts` was counted from the 200-row ring, not from the per-model samples, which keep
  every request of the window.
- **Guard:** crates/huddle-dashboard/tests/x78_counts_cover_the_window.rs:x78_by_session_counts_past_the_ring,
  crates/huddle-dashboard/tests/x78_counts_cover_the_window.rs:x78_failed_and_cancelled_count_past_the_ring
- **Rule:** a count under a window label is summed from the samples that hold the whole window; the ring
  feeds only the recent rows and the lane causes. A series keeps 2000 samples and 64 models are tracked, so a request past either limit is
  not counted.

## 2026-11-18, one unpriced total read three ways on three pages

- **What happened:** the same `priced:false` total read differently per page. Providers showed $116.89
  for Anthropic over 7 days with no mark that 57 of its requests had no list price. Projects hid the
  priced part of `huddle`'s own 7-day sum ($438.42) behind "no price". Usage stacked the day rows into
  a total that added unpriced models at $0 and never said how much that left out, and its chart said
  "No priced requests" only when every row summed to zero.
- **Cause:** each page had its own cost wording. Providers' `priceCell` printed "unpriced model" only
  when a lane had requests, input tokens and a zero cost, and `laneNumbers` dropped `priced` and
  `unpriced_n` from the lane row before the cell was drawn. Usage's total summed `cost_usd` alone.
- **Guard:** crates/huddle-dashboard/tests/x75_unpriced_reads_the_same_everywhere.rs:x75_the_provider_price_cell_uses_cost_cell,
  crates/huddle-dashboard/tests/x75_unpriced_reads_the_same_everywhere.rs:x75_the_lane_numbers_keep_the_priced_flag,
  crates/huddle-dashboard/tests/x75_unpriced_reads_the_same_everywhere.rs:x75_the_usage_total_names_the_unpriced_requests
- **Rule:** one cost wording everywhere (`costCell`): a partial cost names how many requests it left
  out, from the row's `unpriced_n`; a group with nothing priced says "no price".

## 2026-11-18, a reused socket that closed after a part of the answer head was retried

- **What happened:** a request on a pooled socket could be sent a second time on a fresh socket after
  the upstream had already started its answer: a head that arrived in part, then a close, counted as
  a socket that went away before the request. A reused socket that closed after the whole body was
  sent ended as a 502 with nothing to tell it from any other `EUPSTREAM`: the router log of
  2026-11-14 to 2026-11-18 holds 61 such lines, 17 of them `/v1/messages` (3 Anthropic, 14 provider lanes).
- **Cause:** Anthropic and the provider hosts close idle keep-alive sockets, and a request can be
  written onto one just as it closes. The retry rule read hyper's incomplete message as "no answer
  yet", but hyper reports a head cut short the same way.
- **Guard:** crates/huddle-router/tests/x46_stale_socket.rs:x46_a_part_of_a_head_is_never_retried,
  crates/huddle-router/tests/x46_stale_socket.rs:x46_a_full_send_on_a_reused_socket_is_counted_not_retried
- **Rule:** a reused socket is retried once, on a fresh socket, only while the body is not fully sent
  and no answer byte came back. A close after the full send is final, and its log line ends with
  `reason=stale-socket-after-full-send`.

## 2026-11-18, a Claude model with a public price cost $0

- **What happened:** `claude-fable-5-2` (29% of 7-day tokens) and `claude-haiku-4-5` showed `priced:false` and a
  cost of $0, so every total holding them was partial.
- **Cause:** the price table had no rows for those two ids, which Anthropic lists at
  platform.claude.com/docs/en/about-claude/pricing.
- **Guard:** crates/huddle-catalog/tests/prices.rs:x86_listed_claude_models_have_a_price,
  crates/huddle-catalog/tests/prices.rs:x86_an_unlisted_model_stays_unpriced
- **Rule:** a Claude id history returns with a public price gets a row in the table; an id Anthropic does not list
  stays unpriced.

## 2026-11-18, three numbers claimed to count sessions and none matched

- **What happened:** a user saw the sidebar Sessions badge read 30 on Overview and 6 on Sessions:
  the badge counted `sessShown()`, which falls back to every session until the range totals load,
  and those load only on Sessions and Projects, so the badge was a different number on every page.
  On Overview the Sessions card read "7 of 30" while its own Top sessions list showed 3 working
  and 4 more waiting for the user's turn.
- **Cause:** two counts keyed on different state sets. The badge read the range-list helper, which
  is page-dependent and falls back until totals arrive; the card counted `sstate(s)!=='idle'`, and
  `sstate` folds `your_turn` into waiting, so a session waiting for the user counted as working,
  and idle-for-days sessions counted too.
- **Guard:** crates/huddle-dashboard/tests/x77_open_sessions_count.rs:x77_the_badge_does_not_depend_on_the_page,
  crates/huddle-dashboard/tests/x77_open_sessions_count.rs:x77_open_sessions_are_the_four_waiting_or_busy_states,
  crates/huddle-dashboard/tests/x77_open_sessions_count.rs:x77_overview_counts_working_only
- **Rule:** one helper (`openSessions`, the states `needs_you`, `working`, `background`,
  `your_turn`) decides what is open now; the sidebar badge counts it on every page, and the
  Overview's Running row shows working sessions of the open ones and names those waiting.
  A page's own range count stays under a title that names the range.

## 2026-11-18, a provider's p95 was its worst bucket's p95

- **What happened:** the Providers table's time to first token showed a p95 that was the p95 of the
  range's slowest 30-second bucket, and a p50 that was a count-weighted mean of bucket p50 values.
  A provider whose slowest minute held its worst requests showed that minute's p95 for the whole
  range, so the number read slower than any representative request.
- **Cause:** `histLatency` combined the latency buckets' own percentiles, but percentiles of groups
  cannot be combined from the groups' percentiles, while the lane totals row already carried the
  true row-level p50 and p95.
- **Guard:** crates/huddle-dashboard/tests/x82_provider_percentiles.rs:x82_lane_latency_reads_the_totals_row,
  crates/huddle-dashboard/tests/history_endpoint.rs:x82_the_totals_row_has_row_level_percentiles
- **Rule:** the Providers table reads a lane's p50 and p95 from its totals row
  (`view=totals&by=lane`), which ranks the range's rows in one pass; no page derives a percentile
  from buckets.

## 2026-11-18, an upstream that stalled the TLS handshake held a pre-dial and hung a request dial

- **What happened:** an upstream that accepted TCP and never answered the TLS handshake kept a
  pre-dial's `warming` flag, one pool permit and its task until the peer or the OS closed the
  socket, so no later pre-dial started. A request dial to the same upstream hung the same way.
- **Cause:** `tls.connect` in the upstream client's `connect` had no deadline; DNS and each TCP
  attempt had one, the handshake after them did not.
- **Guard:** crates/huddle-router/tests/x132_tls_stall.rs:x132_a_stalled_warm_gives_up,
  crates/huddle-router/tests/x132_tls_stall.rs:x132_a_request_is_not_held_by_a_stalled_warm,
  crates/huddle-router/tests/x132_tls_stall.rs:x132_a_request_dial_that_stalls_in_tls_fails_within_the_deadline,
  crates/huddle-router/tests/x132_tls_stall.rs:x132_the_give_up_line_names_the_api_and_no_host
- **Rule:** every upstream dial, pre-dial or request, gives its TLS handshake `dial::TLS_DEADLINE`
  (5 s). A pre-dial that hits it closes its socket, frees its flag, permit and task, and logs one
  line with `phase=tls target=api` and no host, address or query.

## 2026-11-18, one session described two ways on two pages

- **What happened:** a user reading the Agents page beside the Sessions page saw the same moment
  described twice. The session row said "Your turn" while its agent row said "Waiting on you"; a
  session showing "Needs you" listed its agent as "Running".
- **Cause:** each page worded waiting its own way. `agents.js` `agentStatePill` hardcoded
  "Waiting on you" for the agent's own `waiting` state, `sessions.js` `sessPill` worded the
  session's state, and nothing tied the two to one table.
- **Guard:** crates/huddle-dashboard/tests/x84_waiting_has_one_wording.rs:x84_one_wording_table
- **Rule:** one wording table (`WAIT_WORD` in `core.js`) words a session state on every page;
  `agentStatePill` words a waiting agent from its session's state, so the agent row and the
  session row always agree.

## 2026-11-18, one repository showed as several projects with split cost

- **What happened:** a user saw `huddle` and its worktrees `dd-x3` and `L76-…` as separate projects
  on the Projects page, each with its own requests, tokens and API price, so no row showed what the
  repository really spent.
- **Cause:** history totals are keyed by the project name the request's session carried, and rows
  written from a worktree carry the worktree's folder name; the page looked a project's totals up
  by its display name, so every old folder-name key stayed a separate total.
- **Guard:** crates/huddle-dashboard/tests/x88_projects_by_repository.rs:x88_project_totals_sum_every_member_key
- **Rule:** a project carries `keys`, every history key its sessions, worktrees and jobs were filed
  under, and `hOfProject` sums all of them; percentiles cannot merge across keys, so they read
  `null` when more than one key contributes.

## 2026-11-18, three pages showed three different request rates

- **What happened:** at one moment the sidebar badge read 1.0/s (average of the last 10
  seconds), an Overview card read 0.5/s (5 minutes of history buckets) and the Router page read
  0.6/s (average of the last 60 seconds): three numbers for one fact, and only the tooltips
  said which window each one averaged.
- **Cause:** each place computed its own rate over its own window: the badge averaged
  `PS.slice(-10)`, the Overview card divided history buckets by their span, and the Router page
  averaged `PS.slice(-60)`.
- **Guard:** crates/huddle-dashboard/tests/x80_one_request_rate.rs:x80_the_rate_helper_lives_in_core,
  crates/huddle-dashboard/tests/x80_one_request_rate.rs:x80_badge_and_overview_use_it
- **Rule:** one helper (`rateNow`, the average of the last 60 seconds of `PS`) is the request
  rate; the sidebar badge, the Overview's Running row and the Router page all read it, and each
  one says "last minute".

## 2026-11-18, the dashboard read unknown tokens as 0

- **What happened:** a request whose usage never arrived (a cancelled stream, an answer cut
  early) showed `0` tokens and `$0.00`. Zero means "none used"; here it meant "unknown".
- **Cause:** the totals query summed the unknown token columns as zeros, and the page cells had
  no way to say "not recorded", so a row with no recorded usage read like a row that used none.
- **Guard:** crates/huddle-dashboard/tests/x87_not_recorded.rs:x87_a_token_cell_has_a_not_recorded_branch,
  crates/huddle-dashboard/tests/history_endpoint.rs:x87_a_row_without_usage_is_flagged
- **Rule:** a token cell prints a number only when the row recorded tokens; an unknown count
  reads "not recorded", and a recorded zero still reads 0. Totals rows carry an `n_unknown`
  count, and search rows a `usage_known` flag.

## 2026-11-18, the Overview's live p50 was an average of the models' p50 values

- **What happened:** the Overview's time-to-first-token number on the live range was a
  count-weighted mean of the per-model rows' own p50, with a p95 built the same way. Nine fast
  requests on one model and one slow request on another showed a p95 near the fast model's,
  hiding the one request a user was actually waiting on. The chart drew a bucket whose requests
  had no first-token time as 0 ms, so unknown read as instant.
- **Cause:** percentiles cannot be combined from the groups' percentiles: the Overview averaged
  `ModelRow` p50 and p95 weighted by request counts instead of ranking the window's requests
  together.
- **Guard:** crates/huddle-dashboard/tests/x81_window_latency.rs:x81_percentiles_are_over_every_request,
  crates/huddle-dashboard/tests/x81_window_latency.rs:x81_no_first_token_time_is_null,
  crates/huddle-dashboard/tests/x81_window_latency.rs:x81_overview_reads_the_window_percentiles,
  crates/huddle-dashboard/tests/s32_history_unknown_first_token.rs:s32_a_bucket_without_a_first_token_time_is_unknown
- **Rule:** the snapshot carries `recent_counts.ttft_p50` and `recent_counts.ttft_p95`, which rank
  every request of the 15-minute window in one pass; the Overview reads them, and a bucket without
  a first-token time is a gap in the chart, never 0, on the live range and on a history range.

## 2026-11-18, ten connects at once dialed the api host twice

- **What happened:** ten decrypted CONNECTs that arrived together left two upstream sockets
  dialed instead of one, and the batch gate's `x44_ten_connects_at_once_dial_once` failed on a
  busy machine.
- **Cause:** `warm` pooled its fresh socket before the socket's connection task had run, and a
  hyper sender reads as not ready until then. The next look at the pool (another CONNECT's `warm`,
  or a request's `checkout`) discarded the pre-dialed socket as dead, and the next `warm` dialed
  again.
- **Guard:** crates/huddle-router/tests/x44_tunnel_pre_dial.rs:x134_a_just_pooled_pre_dial_is_never_evicted_as_not_ready
- **Rule:** a pre-dial waits for its sender's `ready()` before it pools the socket, and its idle
  check and `warming` check-and-set share one lock section.

## 2026-11-18, a page said "15 minutes" over 3 minutes of data

- **What happened:** with the 15-minute range picked, the Requests head read "The last 200 model
  requests" while the sidebar and the cards said 15 minutes. The in-memory ring holds 200 rows, so
  under load the page covered a few minutes while the head claimed the range. The same gap hid on
  the Overview's health row: it reads a fixed 15-minute history window and showed "4 of 500 · 0.8%"
  under a 24-hour range without naming a window.
- **Cause:** the head described its buffer, not its data. The range picker was the only window
  word on the page, so every number under it inherited a range it did not follow.
- **Guard:** crates/huddle-dashboard/tests/x92_window_labels.rs:x92_the_requests_head_names_its_span,
  crates/huddle-dashboard/tests/x92_window_labels.rs:x92_a_card_whose_window_differs_says_so
- **Rule:** a head or a card names the window its numbers cover. Requests is a server-filtered
  table, so its head says `Every request in ${rangeText()}`; a card whose source stays at a fixed
  window, like the health row's 15 minutes, says so in its detail line whenever the picked range
  differs.

## 2026-11-19, the Jobs page claimed a worktree and the badge hid its own count

- **What happened:** the Jobs head said each job "runs in its own worktree", while huddle runs a
  job in the caller's folder or the one `--dir` names. The sidebar badge counted unfinished jobs
  under the title "delegated jobs" while the page listed every job in the range: badge 2,
  page 15 rows in the audit of 2026-11-18.
- **Cause:** the head described an isolation huddle does not provide, and the badge title did not
  say which jobs its count holds.
- **Guard:** crates/huddle-dashboard/tests/x117_jobs_wording.rs:x117_the_jobs_head_does_not_claim_a_worktree,
  crates/huddle-dashboard/tests/x117_jobs_wording.rs:x117_the_badge_title_says_unfinished
- **Rule:** a head claims only behaviour huddle has, and a badge title names the set its count
  covers, so the badge never reads as if it agreed with the whole page.

## 2026-11-19, a client that left a silent answer held its request for 600 s

- **What happened:** a client that left while the upstream was silent after the answer head kept
  its in-flight row, its upstream connection and its pool permit until the idle limit (600 s). The
  X52 review found it on HTTP/1.1 and h2.
- **Cause:** `pump` waited on the upstream body without watching the client. It learned the client
  had left only when a send to the client failed, and no send happens while the upstream is silent.
- **Guard:** crates/huddle-router/tests/x136_client_gone.rs:x136_a_client_gone_mid_stream_frees_the_anthropic_request,
  crates/huddle-router/tests/x136_client_gone.rs:x136_a_client_gone_mid_stream_frees_the_lane_request,
  crates/huddle-router/tests/x136_client_gone.rs:x136_a_client_gone_mid_stream_frees_the_h2_request
  (the before-the-head and upload cases in the same file hold the paths that already freed the
  request, and `x136_a_slow_client_is_not_cut` holds that a slow but live client keeps its answer)
- **Rule:** every wait on the upstream races the client's side of the channel, so a client that
  leaves frees the request within a second whether the upstream talks or not.

## 2026-11-19, an HTTP/2 GOAWAY or refused stream could end in a 502

- **What happened:** with every session's requests on one HTTP/2 connection to the API host, a
  request that met a connection going away, or a stream the upstream refused, failed with
  `EUPSTREAM` although the upstream never started on it. A client that stopped reading could hold
  up to 2 MiB of the 5 MiB connection window, so three of them starved every other stream. A
  connection that went silent stayed in the pool, and an upstream that finished TLS and then sent
  nothing held its requests until the 600 s idle limit.
- **Cause:** the retry rule was written for HTTP/1.1 sockets: it needs a reused socket, no answer
  byte on the socket and a body not fully handed over, none of which describe one stream of a
  shared connection. A connection that received GOAWAY still reads as ready until its task next
  runs, so the next request is queued on it and dropped unsent. The windows were hyper's defaults,
  and the connection had no keep-alive ping and no handshake deadline.
- **Guard:** crates/huddle-router/tests/x53_h2_errors.rs:x53_a_request_on_a_going_away_connection_is_sent_again,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_a_refused_stream_retries_on_a_new_connection,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_a_refused_stream_with_a_body_past_the_prefix_is_final,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_a_stalled_reader_never_blocks_another_stream,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_an_idle_dead_connection_is_not_reused,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_a_stalled_h2_handshake_gives_up,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_a_stream_reset_for_another_reason_is_final,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_a_stream_a_goaway_covers_is_final,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_a_burst_refused_together_rides_one_new_connection,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_stalled_clients_never_freeze_another_stream,
  crates/huddle-router/tests/x53_h2_errors.rs:x53_a_protocol_error_from_the_upstream_is_final
- **Rule:** on HTTP/2 a request is sent once more, on a fresh connection, only when the upstream
  never processed its stream: hyper hands the request back unsent, the stream is reset with
  `REFUSED_STREAM`, or it is above the last stream id of the upstream's GOAWAY. Every other HTTP/2
  error is final, and a body that cannot replay keeps its failure. The retry leaves out the
  connection that failed it and goes through the pool, so a burst of refused streams shares one
  new dial. Each stream gets a 512 KiB window and the connection one stream window per stream it
  may carry (100, so 50 MiB); a ping after 30 s of silence, unanswered for 10 s, closes the
  connection; the handshake gives up when the upstream's first frame is not in within 5 s.

## 2026-11-19, one-hour cache writes were priced at the five-minute rate

- **What happened:** a request row held one `cache_write` count, the sum of the five-minute and
  the one-hour cache writes. The answer's `usage.cache_creation` object splits them, and no code
  read it, so a cost computed from the row had to price every write at the five-minute rate and
  came out too low for a one-hour write.
- **Cause:** the usage tap read `cache_creation_input_tokens` only, and the history table had no
  column for the one-hour part.
- **Guard:** crates/huddle-router/src/sse.rs:x129_the_split_is_read_from_a_stream_and_from_a_json_answer,
  crates/huddle-history/tests/x129_cache_write_1h.rs:x129_the_upgrade_adds_the_column_as_null,
  crates/huddle-router/tests/x129_cache_split_row.rs:x129_an_answer_with_the_split_stores_the_one_hour_part,
  crates/huddle-catalog/tests/x130_cache_write_rates.rs:x130_both_parts_are_priced_at_their_own_rate,
  crates/huddle-dashboard/tests/x130_split_cost.rs:x130_a_group_mixing_both_is_not_exact
- **Rule:** the row keeps the one-hour part in `cache_write_1h`, empty when the answer gives no
  split. A price counts that part at the one-hour rate and the rest of `cache_write` at the
  five-minute rate. A row with cache writes and no split is priced at the five-minute rate, and
  the history endpoint's costs that include one carry `cost_exact: false`; the usage command and
  the MCP usage tool do not carry the flag.

## 2026-11-19, the MCP usage tool priced cache tokens twice

- **What happened:** `huddle_usage` priced every cache read and write at the input rate as well as
  at its own rate, so a row with cache tokens cost more there than in the history endpoint and the
  `huddle provider <p> usage` command. One row with a 1M prompt, 600k cache reads and 300k cache
  writes (200k for one hour) cost $12.32 in the tool and $5.12 in the other two. Its `fresh`
  token count included the cache tokens too.
- **Cause:** the stored `tok_in` is the prompt total, cache tokens included. Two callers
  subtracted the cache tokens and the tool did not.
- **Guard:** crates/huddle-catalog/tests/x142_from_stored.rs:x142_the_input_is_the_total_minus_the_cache_tokens,
  crates/huddle-mcp/src/tools/usage.rs:x142_the_usage_tool_prices_cache_tokens_once,
  crates/huddle-mcp/src/tools/usage.rs:x142_fresh_leaves_cache_tokens_out,
  crates/huddle/tests/m3_mcp.rs:x142_the_usage_tool_costs_a_cached_row_like_the_cli,
  crates/huddle/tests/provider_usage.rs:x142_the_cli_costs_a_cached_row_like_the_usage_tool,
  crates/huddle-dashboard/tests/history_endpoint.rs:x142_the_history_endpoint_costs_a_cached_row_like_the_usage_tool
- **Rule:** one function, `TokenCounts::from_stored`, turns a stored row into token counts. Every
  cost and every `fresh` figure reads the plain input from it.

## 2026-11-20, a health read right after start read null

- **What happened:** a health read in the router's first seconds could report the open-file keys
  with no numbers: `open_files_limit` and `open_files` read null. The X161 red run reproduced it
  once in five starts.
- **Cause:** the open-file numbers were first sampled by a 10 s job, so a health read before that
  job's first tick had nothing to report.
- **Guard:** crates/huddle/tests/e2e_router_routing.rs:x161_health_shows_the_open_file_limit_and_count
- **Rule:** the router samples the open-file numbers once before it accepts, so a health read
  always finds numbers; the 10 s job only refreshes them.

## 2026-11-20, an encoded answer was stored unblanked

- **What happened:** with capture on, an answer that arrived with a content-encoding other than
  identity was stored raw: its bytes went to text.db and the record carried only the FLAG_ENCODED
  mark. Redaction cannot see inside compressed bytes, so a secret in such an answer was stored
  unblanked. A request sent with a content-encoding was captured raw the same way.
- **Cause:** `FLAG_ENCODED` only marked the record, and redaction cannot see inside compressed
  bytes, so nothing in an encoded body was ever blanked.
- **Guard:** crates/huddle-router/src/capture/recorder.rs:x165_an_encoded_answer_stores_no_body_and_is_marked_lost,
  crates/huddle-router/src/capture/recorder.rs:x165_an_identity_answer_is_stored_as_before,
  crates/huddle-router/src/lane.rs:x165_identity_only_reads_every_value_and_every_token,
  crates/huddle-router/tests/x104_answer_tap.rs:x165_an_encoded_request_stores_no_body_and_is_marked_lost,
  crates/huddle-router/tests/x104_answer_tap.rs:x165_a_non_ascii_encoding_value_stores_no_body,
  crates/huddle-router/tests/x104_answer_tap.rs:x165_a_second_encoding_header_after_identity_stores_no_body
- **Rule:** with capture on, a body with a content-encoding other than identity is never stored;
  the record is marked lost. Every content-encoding value must read as `identity` (every comma
  token, case apart): an answer is stored with no answer bytes and a request is sent no tap, so
  no encoded byte reaches text.db. An identity answer stores as before.

## 2026-11-20, a silent proxy held a dial for 600 s

- **What happened:** a request sent through an HTTPS proxy that never answered its CONNECT held
  the request for 600 s: the CONNECT dial waited the idle limit, its answer waited the idle limit
  again, and the TCP connect inside had no deadline of its own. The black-holed-address case of
  2026-11-18 bounds a dial's addresses; it names no wait for a proxy's answer.
- **Cause:** the proxy CONNECT dial and its answer waited the idle limit (600 s).
- **Guard:** crates/huddle-router/tests/x166_proxy_deadline.rs:x166_a_proxy_that_never_answers_connect_fails_the_request_in_time,
  crates/huddle-router/tests/x166_proxy_deadline.rs:x166_a_slow_but_answering_proxy_still_works,
  crates/huddle-router/src/connect.rs:x166_a_blind_tunnel_through_a_silent_proxy_closes_in_time,
  crates/huddle-router/src/connect.rs:x166_the_blind_dial_gives_the_proxy_the_shared_answer_deadline,
  crates/huddle-router/src/dial.rs:x166_the_connect_answer_deadline_is_ten_seconds,
  crates/huddle-router/src/upstream.rs:x166_both_constructors_default_the_proxy_answer_to_the_constant
- **Rule:** the proxy path has its own connect and answer deadlines (`CONNECT_ANSWER_DEADLINE`,
  10 s): the proxy is resolved and its addresses raced like a direct dial, and the wait for its
  CONNECT answer gives up in 10 s. The direct dial path keeps its own deadlines. A failed proxy
  dial names `target=api`, never the proxy's host.

## 2026-11-29, a whole answer could be recorded as a client that left

- **What happened:** a CI run recorded a 200 answer that reached the client in full as "client
  left" (499) with no tokens, so the dashboard showed the request with its session and an empty
  token count. It happened once, on a loaded runner, to a non-streamed Anthropic answer through
  CONNECT; the same race fits any answer with a Content-Length on any path.
- **Cause:** hyper's server drops the client's side of an answer the moment it writes the last
  announced byte, without asking the body for its end. The pump watched that close first
  (`biased`), so when its thread paused between handing over the last frame and reading the
  upstream body's end, the close won and the answer ended as `ClientClosed`: no usage, no
  pooled socket.
- **Guard:** crates/huddle-router/src/anthropic.rs:x256_a_body_at_its_announced_length_is_whole_when_the_server_drops_its_side,
  crates/huddle-router/src/anthropic.rs:x256_an_h2_body_with_no_bytes_owed_is_whole_before_its_end_stream_flag
- **Rule:** an answer body that has reached its announced length is whole: the pump ends it as
  finished before it looks at the client's side, on HTTP/1 by the body's end and on HTTP/2 by a
  remaining size of 0, before the END_STREAM flag. Only a close while bytes are still owed by the
  upstream is a client that left.

## 2026-11-30, an e2e request lost a refused answer to a reset

- **What happened:** `x248_a_post_without_origin_or_to_a_dashboard_host_with_a_port_changes_nothing`
  failed about 1 run in 5 at "the router answered", although the router had sent its 403.
- **Cause:** the e2e helper `try_request` wrote the head and the body in two writes and dropped
  the whole exchange on any write or read error. The router refuses such a POST on its headers
  and closes without reading the body; a body that lands after that close gets a TCP reset, and
  the reset failed the write or the read after the 403 had arrived.
- **Guard:** crates/huddle/tests/p8_refused_post_answer.rs:p8_a_post_refused_on_its_head_still_returns_the_answer_sent_before_the_reset,
  crates/huddle/tests/p8_refused_post_answer.rs:p8_a_connection_closed_before_any_answer_returns_none
- **Rule:** an e2e client writes a request in one write and keeps an answer that arrived before a
  reset. Only a connection that sent no answer is a failed request.

## 2026-11-30, a slow runner let a credit reading in while requests flowed

- **What happened:** `l28_no_reading_is_taken_while_requests_keep_flowing` failed once on a macOS
  CI runner with one sessions reading where it expects none. The credit code was unchanged.
- **Cause:** the test finished a request every 10 ms on tokio's real clock and expected the
  200 ms quiet wait never to end. A runner that stalls the test process for more than 200 ms
  while both tasks wait ends that wait before the next finish is sent, and the pass reads once,
  as it should after a real quiet spell. The test raced the clock; the code was right.
- **Guard:** crates/huddle-dashboard/src/dashboard.rs:l28_no_reading_is_taken_while_requests_keep_flowing
- **Rule:** a test that proves a timer does not fire runs on a paused clock
  (`#[tokio::test(start_paused = true)]`), so time moves only when every task waits and a stall
  cannot open a gap the test did not ask for.

## 2026-11-30, a gate outlived its cancelled driver

- **What happened:** the read-only sweep found that a job's gate command (`--gate "cargo test"`)
  kept running in the user's folder after a cancel or the sweep had ended its driver.
- **Cause:** a gate runs as `/bin/sh -c` in its own process group, and `harness.toml` named only
  the harness. A cancel terminated the driver's group and reaped the harness, so nothing ended
  the gate, and its 600 s timeout died with the driver.
- **Guard:** crates/huddle-jobs/tests/driver_checks.rs:s01_a_gate_running_when_its_driver_is_reaped_is_ended_with_it
- **Rule:** every child a driver starts in its own process group is recorded in `harness.toml`
  the moment it starts, so a cancel or the sweep ends whichever one runs.

## 2026-11-30, a login profile that left a background job hung the router at start

- **What happened:** a `.zprofile` that starts a job with `&` hung the router at start: the
  listener was never served and requests queued unanswered for as long as the job lived. The same
  wait could hold a job's gate past its own timeout.
- **Cause:** `run_tool` reaped the shell, then joined its readers, which read stdout and stderr
  to EOF with no deadline; the background job held both pipes open. The timeout covered only the
  shell itself. The daemon read the login shell while it built the harness reader, on its async
  engine, before it served the listener.
- **Guard:** crates/huddle-procs/tests/run_tool.rs:s15_a_background_job_holding_stdout_does_not_hold_the_run,
  crates/huddle-dashboard/src/feed/checks/harnesses.rs:s15_building_the_reader_does_not_run_the_login_shell
- **Rule:** once a tool's leader is reaped, its pipes get `PIPE_DROP` (500 ms) to reach EOF and
  are then dropped. The login shell is read on the harness reader's first read, which the cache
  runs on a blocking thread.

## 2026-11-30, uninstall left the base URL at a stopped router

- **What happened:** a user with their own `HTTPS_PROXY` got base-URL mode at setup. After any
  other write to settings.json, uninstall answered "not ours", left `ANTHROPIC_BASE_URL` at the
  router and stopped the router, so every new Claude Code session called a dead port.
- **Cause:** undo's "the proxy is no longer huddle's" stop judged the user's own proxy, which
  huddle never wrote.
- **Guard:** crates/huddle-setup/tests/settings_undo.rs:s67_base_url_mode_undo_takes_the_router_base_url_out
- **Rule:** undo judges only the keys huddle wrote; a proxy huddle did not write never stops it.

## 2026-11-30, uninstall wrote over the user's later edits of huddle's keys

- **What happened:** uninstall put back the values huddle had found, whatever the user wrote
  since: a `NO_PROXY` entry added after setup was lost, and a `NODE_EXTRA_CA_CERTS` the user
  re-pointed was deleted.
- **Cause:** the slow path restored every key in the ledger blindly; only tool search checked
  that it still held what huddle wrote.
- **Guard:** crates/huddle-setup/tests/settings_undo.rs:s69_a_no_proxy_the_user_edited_after_the_patch_stays,
  crates/huddle-setup/tests/settings_undo.rs:s69_a_ca_path_the_user_repointed_stays
- **Rule:** undo puts a key back only while it still holds what huddle wrote.

## 2026-11-30, a saved link with a range huddle no longer keeps left the dashboard blank

- **What happened:** a link such as `#requests?from=…&to=…` whose start had aged past the kept 90
  days, or whose start was not before its end, opened a blank page. On a first load the page then
  never polled until the hash was changed by hand.
- **Cause:** the list page applied the link's range through the time picker's Apply path, which
  writes its error into the picker's message line. That line exists only while the picker is
  open, so the write threw inside render, and on a first load the throw also stopped the boot
  script before it started polling.
- **Guard:** crates/huddle-dashboard/tests/s30_saved_range_link.rs:s30_a_start_older_than_the_kept_history_keeps_the_range,
  crates/huddle-dashboard/tests/s30_saved_range_link.rs:s30_a_start_not_before_the_end_keeps_the_range
- **Rule:** a range from a link is checked before it is applied; one huddle cannot show leaves the
  link and the page keeps its current range. The picker writes an error only into a message line
  that exists.

## 2026-11-30, a config.toml that did not parse pruned history at 90 days

- **What happened:** a user with `[history] keep_days = 365` who left a typo or a duplicate key
  anywhere in `config.toml` lost every row older than 90 days at the next daily prune, with no
  log line.
- **Cause:** `keep_days` answered the 90-day default for a file that did not parse, the same as
  for a missing key, and the prune used that answer.
- **Guard:** crates/huddle-daemon/src/history_upkeep.rs:s16_a_config_that_does_not_parse_skips_the_prune,
  crates/huddle-daemon/src/history_upkeep.rs:s78_a_keep_days_that_is_not_a_positive_whole_number_skips_the_prune,
  crates/huddle-daemon/src/history_upkeep.rs:s78_a_history_that_is_not_a_table_skips_the_prune,
  crates/huddle-daemon/src/serve.rs:s78_a_skipped_prune_logs_one_line_that_names_the_cause_not_the_text
- **Rule:** a prune runs only on a `config.toml` that is missing or parses, with `history`
  absent or a table (`history = {}` counts), and `keep_days` in it absent (90 days) or a positive
  whole number. A file that cannot be read or does not parse, a `history` that is not a table
  (`history = 5`, `[[history]]`), or a `keep_days` such as `"365"`, `365.0`, `0` or `-5`, skips
  the prune and writes one log line per pass that names the file, the table or the key, never
  their text.

## 2026-11-30, after a handover, stop left the old router draining

- **What happened:** after a handover, `huddle router stop` reported Stopped while the old
  supervisor and its draining worker kept running for up to the 600 s drain, still holding open
  tunnels and the old binary; `huddle uninstall` left them behind too.
- **Cause:** at the handover the supervisor dropped the router lock with the listener, before it
  waited for its worker. The taker then took the lock and wrote the record, so `stop` could prove
  only the taker.
- **Guard:** crates/huddle/tests/s17_handover_stop.rs:s17_stop_after_a_handover_ends_the_old_supervisor_and_its_draining_worker
- **Rule:** a router that hands over keeps the router lock until its own drain ends; only the
  listener goes at once. `stop` ends the lock holder after the record's router.

## 2026-11-30, a short tool that ignored SIGTERM held its caller for good

- **What happened:** a `--version` probe or a gate tool that ignored SIGTERM never returned, and
  the dashboard's harness check or the job gate waited with it. A tool killed for passing its
  output budget left its children running, holding the output pipes.
- **Cause:** past its timeout `run_tool` sent the group one SIGTERM and then polled for the
  leader's exit with no end. The budget kill sent SIGKILL to the leader only, with no check that
  the leader was still unreaped, so it could reach a reused pid.
- **Guard:** crates/huddle-procs/tests/run_tool.rs:s18_a_tool_that_ignores_sigterm_is_killed_past_the_grace,
  crates/huddle-procs/tests/run_tool.rs:s18_the_budget_kill_ends_the_whole_group
- **Rule:** a timed-out tool's group gets SIGTERM, then SIGKILL 2 s later. The budget kill
  SIGKILLs the whole group. Neither signals once the leader is reaped.

## 2026-11-30, a history database that would not open stopped history for good

- **What happened:** a read of the code found that the history writer and fill threads returned
  when their first open failed, so every later row and credit was dropped while the router kept
  serving, and nothing said why.
- **Cause:** both threads opened the database once, before their loop, and ended on an error
  (a schema written by a newer huddle, a lock held past the 5 s busy wait, a full disk, a
  read-only state folder) without a log line.
- **Guard:** crates/huddle-history/src/writer.rs:s40_a_writer_that_cannot_open_the_database_retries_on_the_next_row,
  crates/huddle-daemon/src/history_sink.rs:s40_both_threads_log_a_database_they_cannot_open
- **Rule:** a thread that owns a database connection logs a failed open and opens again on its
  next batch; it never ends while its queue is open.

## 2026-11-30, lost history rows were counted where no one could see them

- **What happened:** a read of the code found that the history writer counted every row it lost
  (a full queue, a failed write, a database that would not open) and nothing read the count, so a
  history missing rows looked complete.
- **Cause:** `Writer::dropped` had no caller outside tests: not the health answer, not the
  dashboard, not a log line.
- **Guard:** crates/huddle/tests/e2e_router_routing.rs:s44_health_reports_the_history_rows_the_writer_dropped,
  crates/huddle-daemon/src/history_sink.rs:s44_the_bridge_reports_the_rows_its_writer_dropped
- **Rule:** a count of lost data is reported where a user can read it; the router health answer
  carries `history_dropped`.

## 2026-11-30, an install cut short left a patch nothing could undo

- **What happened:** a failure between the settings.json write and the ledger write (a crash, a
  full disk) left the proxy keys in settings.json with no ledger. A re-run saw nothing to change,
  uninstall said there was nothing to undo, and it deleted `settings.json.pristine`, the one
  byte-exact copy of the user's original.
- **Cause:** the install patch wrote settings.json before the ledger that records it.
- **Guard:** crates/huddle-setup/tests/settings_undo.rs:s70_a_failed_ledger_write_leaves_the_patch_undoable
- **Rule:** the ledger lands before the file it records.

## 2026-11-30, a copy of settings.json could be read or redirected while it was written

- **What happened:** the pristine copy, the backup and the ledger, all meant to be 0600, were
  written through a temp file opened with the umask mode (0644), and a file or link already at
  the predictable temp name received the bytes. settings.json can hold `ANTHROPIC_API_KEY`.
- **Cause:** the setup crate kept its own writer that opened the temp file with `File::create`
  instead of the shared one.
- **Guard:** crates/huddle-setup/tests/settings_undo.rs:s71_the_pristine_copy_never_lands_in_a_planted_temp_file,
  crates/huddle-config/tests/atomic.rs:s71_a_planted_link_at_the_temp_name_never_receives_the_bytes
- **Rule:** a private file is written through a temp file opened `create_new` with mode 0600.

## 2026-11-30, an unreadable providers.toml was replaced by the default list

- **What happened:** with `providers.toml` present but unreadable (a wrong mode after a restore,
  an I/O error), a provider's setup rewrote it from the default list; every other enabled
  provider's lane and the user's comments were gone, and those models fell through to Anthropic.
- **Cause:** the edit path treated every read error as a missing file.
- **Guard:** crates/huddle-config/tests/providers_file.rs:s72_an_unreadable_file_is_refused_not_replaced
- **Rule:** only a missing file starts from the default; any other read error refuses the edit.

## 2026-11-30, a descendant that kept writing held a streamed run's wait

- **What happened:** a harness whose leader exited while a descendant it left behind kept
  writing at least every 100 ms never finished: `Streaming::wait` never returned, and the lines
  kept filling the unbounded line queue and the stdout log.
- **Cause:** `pump` checked the drop flag only when a 100 ms poll found nothing to read, so a
  steady writer kept the stdout reader alive past `PIPE_DROP`.
- **Guard:** crates/huddle-procs/tests/stream_base.rs:s23_a_descendant_that_keeps_writing_does_not_hold_the_wait
- **Rule:** `pump` checks the drop flag on every pass; once it is set the reader stops, whatever
  is still being written.

## 2026-11-30, a project called constructor stopped the dashboard

- **What happened:** a session whose project folder is named `constructor`, `toString`,
  `valueOf`, `hasOwnProperty` or `__proto__` stopped every page from updating, and so did a
  request whose session header carried one of those names. A link with `#constructor`,
  `#__proto__` or a list filter such as `#requests?-constructor=x` threw inside render before
  the page started polling.
- **Cause:** the page kept projects, sessions, list filters and other groups in plain objects
  keyed by names from outside the page, and picked the page with `PAGES[hash]`. A plain object
  answers those names with what it inherits from `Object.prototype`, so a lookup got a function
  or a page that does not exist, and the next line threw.
- **Guard:** crates/huddle-dashboard/tests/s36_untrusted_keys.rs:s36_a_project_named_like_an_object_method_is_listed,
  crates/huddle-dashboard/tests/s36_untrusted_keys.rs:s36_a_hash_naming_an_object_method_opens_the_overview,
  crates/huddle-dashboard/tests/s36_untrusted_keys.rs:s36_a_list_link_naming_an_object_method_is_ignored,
  crates/huddle-dashboard/tests/s36_untrusted_keys.rs:s36_a_session_header_named_like_an_object_method_is_counted,
  crates/huddle-dashboard/tests/s38_zone_changes_in_range.rs:s38_a_model_named_like_an_object_method_is_counted
- **Rule:** a map keyed by a name from outside the page (a folder, a repository, a session, a
  model, a lane, a hash key) has no inherited keys (`Object.create(null)`), and a page is opened
  only when `PAGES` has it as its own key.

## 2026-11-30, a failed copy into bin left the huddle link dangling

- **What happened:** a read of the code found that when setup or update could not copy the new
  binary into `bin/` (a full disk, a read-only or missing folder), it still pointed `bin/huddle`
  at the missing file. `settings.json` kept the proxy on the router, the hooks found no binary
  and stayed silent, nothing brought the router back after the next reboot, and
  `/huddle:uninstall` said to run setup first. An update broke an install that worked.
- **Cause:** `fetch_release`'s status was its trailing `rm -f`'s, always 0, whatever its chmod
  and moves did; the link switch and the local build's move were never checked either.
- **Guard:** crates/huddle/tests/bootstrap_download.rs:s49_a_failed_copy_into_bin_leaves_no_dangling_link,
  crates/huddle/tests/bootstrap_download.rs:s49_a_failed_link_switch_on_a_first_setup_patches_nothing,
  crates/huddle/tests/e2e_update.rs:s49_a_failed_copy_into_bin_keeps_the_working_install,
  crates/huddle/tests/e2e_update.rs:s49_a_failed_link_switch_keeps_the_old_link_and_says_so,
  crates/huddle/tests/bootstrap_cargo.rs:s49_a_failed_move_of_the_built_binary_exits_and_leaves_no_link,
  crates/huddle/tests/bootstrap_cargo.rs:s49_a_killed_download_leaves_no_temp_file
- **Rule:** the link moves only after the binary is in place, every step's status is checked,
  and a failed or killed run removes its own temp files.

## 2026-11-30, two huddle commands could lose each other's settings.json edit

- **What happened:** two huddle commands editing settings.json at once (setup and a provider's
  setup from the dashboard) could both pass the "file unchanged" check before either renamed, so
  one write was lost without an error.
- **Cause:** the compare and the rename were not serialized between huddle's own writers.
- **Guard:** crates/huddle-setup/tests/settings_patch.rs:s73_a_patch_waits_for_another_huddle_writer
- **Rule:** every huddle command that edits settings.json holds the settings lock in the state
  folder for its whole read, compare and write.

## 2026-11-30, removing the last provider kept its lane serving with the deleted key

- **What happened:** a read of the code found that `huddle provider <p> remove` on the only
  enabled provider left that provider's lane in the router. Requests for its models kept
  signing with the key the command had just deleted from the keystore, until the router
  restarted, while the dashboard showed the lane disabled. Removing one of two providers
  dropped its lane as it should.
- **Cause:** the providers.toml watch answered "keep" on an empty list, and `Router::reload`
  returned early on one, so the old lanes and their key caches stayed.
- **Guard:** crates/huddle-router/tests/x51_route_table.rs:s57_removing_the_last_provider_drops_its_lane,
  crates/huddle-daemon/src/reload.rs:s57_disabling_every_provider_swaps_to_no_lanes
- **Rule:** the lanes always follow providers.toml, an empty list included; with no lane every
  model goes to Anthropic.

## 2026-11-30, a captured answer that streamed past 10 minutes lost its text

- **What happened:** a read of the code found that with capture on, a request whose answer was
  still streaming 10 minutes after its request body arrived (a long turn with extended
  thinking) was swept as stalled: its text was dropped, and when the answer ended its last
  messages were refused with a warning that blamed a reused id.
- **Cause:** the recorder measured its end wait from a record's first message, not its latest.
- **Guard:** crates/huddle-router/tests/x106_recorder.rs:s59_an_answer_that_streams_past_end_wait_is_still_stored
- **Rule:** a wait for a stream's end counts from the stream's latest bytes, so only a stalled
  stream is cut.

## 2026-11-30, a compact bearer header reached router.log unmasked

- **What happened:** a line printed to the daemon's output in a compact shape such as
  `{"authorization":"Bearer abc.def"}` or `Authorization:Bearer abc.def` was filed in
  `router.log` (mode 0644) with the token whole. A Z.ai `id.secret` key or a MiniMax JWT has no
  `sk-` prefix, so the key mask did not catch it either.
  The same held for an `authorization: <key>` header with no scheme, the shape huddle uses for
  Z.ai, and for a second secret header in the same space-free token.
- **Cause:** the output redactor split lines on spaces and matched `bearer` only as a whole
  token after trimming non-letters, so `authorization":"bearer` never matched. It masked no
  `authorization` value by name, and stopped at the first header it found in a token.
- **Guard:** crates/huddle-daemon/tests/b3_output.rs:s22_a_bearer_token_in_compact_shapes_is_redacted,
  crates/huddle-daemon/tests/b3_output.rs:s22_an_authorization_value_without_a_scheme_is_redacted,
  crates/huddle-daemon/tests/b3_output.rs:s22_two_secret_headers_in_one_compact_token_are_both_redacted,
  crates/huddle-daemon/tests/b3_output.rs:s22_an_authorization_value_after_spaced_separators_is_redacted,
  crates/huddle-daemon/tests/b3_output.rs:s81_leftover_header_shapes_are_redacted
- **Rule:** the redactor masks `authorization`, `proxy-authorization` and `x-api-key` values by
  name through one shared scan: the name, then tabs or spaces, then a separator (`authorization
  = T` counts; `authorization failed` does not). It also masks the token after `Bearer` wherever
  that word stands on its own. Every match in a token counts: the mask runs from the earliest value to the
  token's end, and a value that starts in the next token masks that one too. Percent-encoded
  separators (`%3A`, `%20`), escaped JSON, an `=>` arrow and a tab after `x-api-key` count as
  gaps, and an unknown scheme word (`Token`, `Digest`) is masked with the token after it.

## 2026-11-30, a refused thread could abort the router or its supervisor

- **What happened:** under thread pressure, one local connection to `handover.sock`, one worker
  restart, or one short tool run (`run_tool`) could end the router or its supervisor.
- **Cause:** those paths started threads with `std::thread::spawn`, which panics when the OS
  refuses a thread, and `panic=abort` turns that panic into the process ending.
- **Guard:** crates/huddle-daemon/src/supervisor.rs:s25_the_daemon_control_paths_start_no_bare_thread,
  crates/huddle-procs/tests/run_tool.rs:s25_run_tool_starts_no_bare_thread
- **Rule:** the daemon's control paths and `run_tool` start threads with `thread::Builder`. A
  refused handover answer drops that connection and logs one line; a refused worker reaper kills
  the worker and counts as a failed start; a refused tool thread ends the tool's group and
  returns the error.

## 2026-11-30, other spellings of this machine let a router chain to itself

- **What happened:** with `HTTPS_PROXY` set to `http://0.0.0.0:4835`, `http://[::ffff:127.0.0.1]:4835`,
  `http://localhost.:4835` or `http://LOCALHOST:4835`, the daemon kept the proxy and sent its
  upstream requests through itself, each one looping until descriptors ran out: the
  "routed through another router" fault of 2026-10-21, by another spelling.
- **Cause:** `is_loopback` accepted only lowercase `localhost` and `IpAddr::is_loopback`, which
  is false for `0.0.0.0`, `::` and an IPv4-mapped `::ffff:127.0.0.1`, and for a trailing dot or
  another letter case.
- **Guard:** crates/huddle-daemon/src/nochain.rs:s26_every_spelling_that_reaches_this_machine_is_a_router_on_its_port,
  crates/huddle-daemon/src/nochain.rs:loopback_is_a_real_ip_or_localhost
- **Rule:** a host counts as this machine when a connection to it lands here: `localhost` in any
  case, with or without a trailing dot, a loopback or unspecified IP, or an IPv4-mapped loopback.

## 2026-11-30, an abandoned huddle_run wait held a router thread for good

- **What happened:** a `huddle_run` call that waited for its report held one blocking-pool
  thread of the router, polling every 5 s, until a restart. That happened when the client
  cancelled the call or closed the connection, and when the job's record could no longer be
  read (its folder removed, the record unreadable).
- **Cause:** `wait_for_report` looped with no end. It `continue`d on every failed read, and
  dropping the async call does not stop its blocking thread.
- **Guard:** crates/huddle-mcp/src/tools/delegation.rs:s27_a_job_whose_record_cannot_be_read_ends_the_wait,
  crates/huddle-mcp/src/tools/delegation.rs:s27_a_caller_that_left_ends_the_wait
- **Rule:** a blocking tool gets a cancel flag that its call sets when it is dropped. The wait
  checks it every 100 ms and also ends after twelve failed reads of the record in a row. The
  job itself keeps running.

## 2026-11-30, uninstall brought back an old router address

- **What happened:** settings.json still named an earlier huddle router (`HTTPS_PROXY` and
  `ANTHROPIC_BASE_URL` at the default port). Setup moved the proxy and took the base URL out;
  uninstall put both back from the backup, so every new Claude Code session called a stopped
  router.
- **Cause:** undo restored the bytes and values huddle found, and those already held huddle's
  own earlier address.
- **Guard:** crates/huddle-setup/tests/settings_undo.rs:s76_uninstall_never_brings_back_an_old_router_address,
  crates/huddle-setup/tests/settings_undo.rs:s76_the_slow_path_drops_an_old_router_address_too,
  crates/huddle-setup/tests/settings_undo.rs:s76_a_local_gateway_on_another_port_is_kept,
  crates/huddle-setup/tests/settings_undo.rs:s76_an_old_address_on_huddles_own_port_is_dropped
- **Rule:** undo never writes back a huddle router address (the default port or huddle's own); a loopback address on another port
  is the user's and stays.

## 2026-11-30, a recorder thread that could not start turned capture off silently

- **What happened:** a read of the code found that when the first captured request could not
  start the recorder thread (the process at its thread limit), capture stayed off for the life
  of the router: every later text was dropped and nothing was logged, while the dashboard said
  capture was on.
- **Cause:** the thread was started inside `OnceLock::get_or_init`, which kept the failed
  start's `None` for good, and the failure was never logged.
- **Guard:** crates/huddle-router/src/capture/recorder.rs:s62_a_recorder_thread_that_fails_to_start_is_logged_and_started_again
- **Rule:** a background thread that fails to start is logged once and started again by the
  next caller; only a started thread is kept.

## 2026-11-30, the session reader held the place of every log it had ever read

- **What happened:** with Claude Code's `cleanupPeriodDays` raised past 30, the daemon's history
  fill kept a saved place and a request-id list for every session log it had read since start,
  so its memory grew with uptime.
- **Cause:** S21 keeps each log's place across fills. A place went only when its file was
  deleted, shrank or was re-read, never when the log aged out of the widest fill window.
- **Guard:** crates/huddle-daemon/src/history_upkeep.rs:s80_a_log_older_than_the_wide_window_drops_its_cursor
- **Rule:** every fill drops the place of a log last modified before the 30-day wide window, or
  gone: no fill reads such a log again.

## 2026-11-30, accept could commit the user's own uncommitted work

- **What happened:** the read-only sweep found that `/huddle:result <id> --accept` committed
  everything in the folder, so half-done edits or an untracked file the user had before
  `/huddle:run` (an un-ignored `.env`, a scratch script) landed in a commit under the job's title.
- **Cause:** a job runs in the caller's folder; `submit` only noted `dirty_at_start`, and accept
  ran `git add -A` and committed the whole working tree.
- **Guard:** crates/huddle-jobs/tests/accept.rs:s04_a_dirty_start_commits_only_the_jobs_files,
  crates/huddle-jobs/tests/accept.rs:s04_a_file_with_the_users_and_the_jobs_edits_is_refused_and_nothing_staged,
  crates/huddle-jobs/tests/accept.rs:s04_a_dirty_start_in_a_subfolder_commits_only_the_jobs_files
- **Rule:** a write job that starts on uncommitted changes keeps a snapshot of the folder; accept
  commits only the paths that differ from it, named from the repository's top as
  `:(top,literal)` pathspecs, and refuses before staging anything when a file holds both the
  user's changes and the job's.

## 2026-11-30, a live job read as dead when its start time could not be read

- **What happened:** the read-only sweep found that where the OS refuses to give a process's
  start time (a sandboxed or hardened macOS process, a hidden `/proc` on Linux), the driver
  recorded an empty start token, and the next sweep marked every running job "worker died"
  while its harness was still editing the folder. A second write job was then let into the same
  folder.
- **Cause:** `process_alive` treats an empty token as never alive. That rule is right for
  signalling (never kill a reused pid) and wrong for a liveness verdict.
- **Guard:** crates/huddle-jobs/tests/liveness.rs:s06_a_live_driver_whose_start_token_was_unreadable_keeps_its_job_running,
  crates/huddle-jobs/tests/cancel.rs:s06_a_driver_with_an_unreadable_start_token_is_never_signalled
- **Rule:** a liveness verdict on a record with an empty token asks the pid alone
  (`liveness::record_alive`); a signal still needs `process_alive` with a real token.

## 2026-11-30, two jobs could work in one tree

- **What happened:** the read-only sweep found that a readonly job could start in a folder where
  a write job was running and then fail for the write job's edits ("a readonly job changed files
  in the folder"), and that two write jobs in `repo/` and `repo/crates/x` ran together and edited
  the same files.
- **Cause:** `refuse_busy` compared only write jobs, and only an identical folder.
- **Guard:** crates/huddle-jobs/tests/driver.rs:s08_jobs_in_nested_folders_are_refused_beside_a_write_job_either_way,
  crates/huddle-jobs/tests/driver.rs:s08_a_readonly_or_exec_job_is_refused_beside_a_running_write_job
- **Rule:** one job per tree: any job is refused beside an active write job in the same folder or
  one nested either way, and a write job is refused beside any active job there.

## 2026-11-30, a job read as dead in the moment before its driver record

- **What happened:** the read-only sweep found that the driver moved a job to Running and only
  then wrote its `driver.toml`. A sweep in that gap marked the job "worker died" while the
  harness went on to edit the folder, so a second write job was let into the same folder, and a
  cancel in the gap wrote no stop file and left the harness running.
- **Cause:** `drive` called `claim` (the store update to Running) before `write_driver_record`.
- **Guard:** crates/huddle-jobs/tests/driver.rs:s02_a_job_is_never_running_without_its_driver_record
- **Rule:** a job moves to Running only after its driver's record is on disk.

## 2026-11-30, a large prune could hold the history write lock past the writer's wait

- **What happened:** a read of the code found that `History::prune` deleted every expired row in
  one statement. The first prune after `keep_days` is lowered, or after the router was off for
  weeks, deletes hundreds of thousands of rows in one transaction.
- **Cause:** one transaction held the write lock for the whole delete; a writer batch that
  waited past its 5 s busy timeout failed, and its rows (up to 200) were lost.
- **Guard:** crates/huddle-history/src/history.rs:s46_a_prune_pauses_between_full_steps_so_the_writer_gets_the_lock,
  crates/huddle-history/src/history.rs:s46_a_prune_ends_when_the_pause_says_stop,
  crates/huddle-daemon/src/history_upkeep.rs:s46_a_stopped_prune_ends_after_one_step,
  crates/huddle-daemon/tests/serve_loop.rs:s46_a_handover_ends_a_running_prune
- **Rule:** a bulk delete on a database a writer shares commits in steps of at most 5000 rows,
  pauses between steps, longer than SQLite's longest busy-handler sleep, and ends at the next
  pause when the daemon is stopping or handing over.

## 2026-11-30, a failed orphan scan could keep captured text past its keep

- **What happened:** a review found that once the text prune scanned for unused parts only
  after a delete, a prune whose text delete committed but whose orphan scan then failed left
  those texts' parts (captured message text) behind until some later prune deleted a text. If
  no text was left to expire, the parts stayed past the 7-day keep until a forget. A store a
  0.0.11 router left with unused parts and capture off kept them up to one more keep period.
- **Cause:** the text delete and the orphan scan were two transactions, and nothing remembered
  that a scan was still owed.
- **Guard:** crates/huddle-history/tests/x110_text_prune.rs:s85_a_failed_orphan_scan_leaves_no_expired_part_behind,
  crates/huddle-history/tests/x110_text_prune.rs:s85_parts_left_with_no_text_go_at_the_next_prune,
  crates/huddle-daemon/tests/serve_loop.rs:s85_a_start_removes_orphan_text_parts_with_capture_off
- **Rule:** a delete and the cleanup it makes necessary are one transaction, so a failure undoes
  both and the next run does both again; a store with no text keeps no part; and each router
  start scans once for unused parts, so parts an older build left behind go the first time a
  new router runs, with capture on or off.

## 2026-11-30, a router that lived under an hour never pruned captured text

- **What happened:** a review found that once the hourly text prune was moved one period past
  start (so it no longer raced the start's orphan scan for the write lock), a router that lived
  under an hour never pruned `text.db`. Restarts after a crash, a memory handover, a setup or an
  update, or a laptop shut down each session would keep captured text past the 7-day keep and
  the 2048 MB cap.
- **Cause:** the start step only scanned for unused parts; the prune by age and size had one
  caller, the hourly timer.
- **Guard:** crates/huddle-daemon/src/serve.rs:c05_the_start_prunes_text_past_its_keep,
  crates/huddle-daemon/src/serve.rs:c05_the_first_text_prune_waits_a_period
- **Rule:** every router start prunes captured text by `[capture] keep_days` and `max_mb` right
  after its orphan scan, in the same blocking task, so the two never race; the hourly timer
  takes over one period later.

## 2026-11-30, a panic message went to router.log unmasked

- **What happened:** the crash hook wrote a panic's message straight to `router.log` (mode
  0644). A message that quoted a header value, such as `authorization: <key>`, would have been
  filed whole: the output masker covered stdout and stderr only.
- **Cause:** `install_crash_hook` built the crash line from the panic payload and logged it with
  no masking. The masker lives in the daemon, which the router's crash log does not depend on.
- **Guard:** crates/huddle-router/src/crashlog.rs:s81_the_crash_line_goes_through_the_mask
- **Rule:** the crash hook takes a mask, and `huddle router serve` passes the daemon's output
  masker, so a crash line is masked the same way as any other output line. No code path files a
  bare key (no header name or `Bearer` before it): lane keys go out as `Bearer <key>`, Z.ai's bare
  `authorization` values are marked sensitive, and `SecretString` prints `***`.

## 2026-11-30, a broken config.toml deleted captured text by the defaults

- **What happened:** a review found that a `config.toml` that did not parse made each reader of
  the file fall back its own way. The capture reader went back to the defaults, so the start's
  text prune and the hourly one deleted captured text past 7 days even when the file said to
  keep it longer. The hosts reader dropped every dashboard host while the router ran, and the
  provider lanes kept serving as if nothing were wrong. Nothing told the user which file broke.
- **Cause:** four readers of one file (hosts, capture, history keep time, HTTP/2) each decided
  alone what a broken file meant, and a prune trusted defaults it had not read.
- **Guard:** crates/huddle-daemon/tests/s89_broken_config.rs:s89_a_start_with_a_broken_config_serves_anthropic_only,
  crates/huddle-daemon/tests/s89_broken_config.rs:s89_nothing_is_pruned_while_config_is_broken,
  crates/huddle-daemon/tests/s89_broken_config.rs:s89_a_running_router_keeps_its_last_good_settings,
  crates/huddle-daemon/tests/s89_broken_config.rs:s89_fixing_the_file_ends_reduced_mode,
  crates/huddle-daemon/src/serve.rs:s89_a_prune_pass_deletes_nothing_while_config_is_broken
- **Rule:** one check (`huddle_config::fault::read_config`) decides whether `config.toml` parses,
  and every reader in the router goes through it. A router that starts on a broken file serves
  Claude models only: no provider lane, no capture, no dashboard host. A file that breaks while
  the router runs keeps the last good settings. In both cases no prune deletes anything until the
  file parses, and the log names the file and position, never its text.

## 2026-11-30, a broken providers.toml kept the router down after a reboot

- **What happened:** a review found that `huddle router start` refused to spawn the router when
  `providers.toml` did not parse. The session-start hook starts the router with its output
  thrown away, so after a reboot the router stayed down without a word, and every Claude Code
  request failed, Claude models included.
- **Cause:** the start word read `providers.toml` itself and turned a parse error into a refusal,
  although the daemon already served with no lane when the same file broke while it ran.
- **Guard:** crates/huddle/tests/s90_broken_providers.rs:s90_a_broken_providers_file_does_not_stop_the_start,
  crates/huddle-daemon/tests/start_probe.rs:s90_a_malformed_providers_file_still_spawns_the_router,
  crates/huddle-daemon/tests/s89_broken_config.rs:s90_a_running_router_keeps_its_lanes_when_the_file_breaks,
  crates/huddle-daemon/tests/s89_broken_config.rs:s90_fixing_a_broken_providers_file_brings_the_lanes_back,
  crates/huddle-daemon/tests/s89_broken_config.rs:s90_lanes_stay_off_in_reduced_mode_when_providers_change,
  crates/huddle-daemon/tests/s89_broken_config.rs:s90_fixing_config_keeps_the_providers_hold,
  crates/huddle-config/tests/providers_file.rs:s90_no_providers_error_holds_the_files_text,
  crates/huddle-config/tests/providers_file.rs:s90_a_writer_refuses_a_providers_file_that_does_not_parse_and_keeps_its_bytes,
  crates/huddle-daemon/src/serve.rs:s90_a_text_prune_checks_config_toml_again_before_it_deletes
- **Rule:** no settings file stops the router from starting. A `providers.toml` that does not
  parse gets the same rule as `config.toml`: a router started on it serves Claude models only, and
  one whose file breaks while it runs keeps its lanes. A `providers.toml` that breaks while the
  lanes are held keeps them held, so fixing `config.toml` never lets a provider model reach
  Anthropic. Setup and remove refuse a broken file and leave its bytes as they are. Every
  providers.toml error is built from the parser's line and column, never its message. An empty
  or missing file is valid and enables no provider. Each file is read once per check, and that read feeds every reader, so no
  parser message that quotes the file reaches a line. A text prune checks `config.toml` again in
  its own task right before it deletes.

## 2026-11-30, a misspelled key in config.toml deleted captured text by the defaults

- **What happened:** a review found that each reader of `config.toml` ignored a key it did not
  know and fell back on its own for a value of the wrong type. `[capture] keepdays = 30` was
  ignored, so the text prune deleted captured text at the default 7 days. `keep_days = "ninety"`
  skipped the history prune without a word on the dashboard banner, and `http2 = "no"` kept
  HTTP/2 on without saying so. The words that edit the file quoted the parser's message, which
  can hold a value from the file.
- **Cause:** the file had no one typed shape: each reader decoded only its own table, and
  unknown keys were not refused.
- **Guard:** crates/huddle-daemon/tests/s89_broken_config.rs:s92_a_wrong_config_is_a_fault,
  crates/huddle-config/src/fault.rs:s92_every_default_config_is_no_fault,
  crates/huddle-config/src/fault.rs:s92_a_fault_names_a_plain_key_and_never_a_value,
  crates/huddle/tests/s92_config_fault_words.rs:s92_the_fault_never_shows_a_value,
  crates/huddle/tests/s92_config_fault_words.rs:s92_the_writers_keep_a_good_file_and_its_comments,
  crates/huddle-daemon/src/config_state.rs:s92_a_file_that_breaks_between_two_reads_keeps_the_hold
- **Rule:** `config.toml` decodes into one typed shape that knows every section and key, with
  unknown ones refused; an unknown key, a wrong type or a value out of range is a broken file,
  with the same reduced mode, last good settings and no deletion as a syntax error. A fault names
  the key only when it is a plain word, never a value. The words that edit the file refuse a
  broken one, change nothing, and keep every comment of a good one. A read of providers.toml made
  to end a hold that finds the file broken keeps the lanes held.

## 2026-11-30, a client still sending its body lost the 413 to a connection reset

- **What happened:** the gate's `x49_a_body_over_the_limit_is_still_413` failed now and then with
  a broken pipe or a connection reset. A client that wrote a whole over-limit body and only then
  read got a reset in 49 of 50 runs, never the 413 it was owed.
- **Cause:** the router answered 413 from the `Content-Length` before reading the body and closed
  the connection. Closing a socket with unread bytes in its receive buffer makes the kernel send
  a reset, which throws away the 413 still on its way to the client.
- **Guard:** crates/huddle-router/tests/g07_refused_body.rs:g07_a_client_still_sending_reads_the_413,
  crates/huddle-router/tests/g07_refused_body.rs:g07_the_discard_stops_at_its_byte_bound,
  crates/huddle-router/tests/g07_refused_body.rs:g07_the_discard_stops_at_its_time_bound
- **Rule:** a refused body is read and dropped beside its answer before the connection closes,
  never without a bound: at most the body limit plus 64 KiB and at most 2 s, holding no permit
  and no lock. Nothing read is kept, parsed, logged or recorded.
