# TODO

Findings from a full code review (2026-12-04); `[x]` marks what is done.
Line numbers are against `6f7927f`. Priorities: **P1** can leak workers (cost), lose data or open a
security hole; **P2** is a visible bug or rough edge; **P3** is cleanup.

## P1

### Server: worker leaks and stuck reconcile

- [x] **Recovering pool workers block scale-up forever.** Adopted unknown
  servers are `{ready:false, recovering:true}`. The boot timeout skips them,
  an ERROR server is never deleted, and `ready != true` sets `booting`, which
  stops `ScaleUp::decide`. If the server vanishes, `boot_status` errors and the
  `?` aborts the whole reconcile on every poll
  (`src/server/autoscale.rs:504-509`, `:565`, `:676-692`).
  The fix:
  - time out recovering workers from first sight;
  - delete ERROR servers;
  - drop non-ready entries whose server is gone;
  - leave `recovering` out of `booting`.
- [x] **Unreachable workers never retire.** A failed or timed-out SSH probe
  maps to `busy = true` (`autoscale.rs:761-771`). That refreshes `lastBusy` and
  beats the 5-day expiry and drain, so a dead worker stays billed and takes a
  `maxWorkers` slot. Count consecutive probe failures and retire after N. Let
  `expired` win over `busy`.
- [x] **One error aborts a whole autoscale or reap pass.**
  - Autoscale: `Demand::from_settings(cfg)?` returns early when psql or
    Circus is down, so drains and expiry stop too. Per-worker `?` blocks all
    later workers (`autoscale.rs:554`, `:575-585`, `:596`).
  - Reap: `reap_command.rs:184-311` stops on one failing metadata call or
    delete. `autoscale.rs:474` couples the ad-hoc reap to pool scaling.
  - Fix: log and continue per worker. With unknown demand, don't scale up,
    but keep processing drains and expiry.
- [x] **Process death mid-flow orphans workers.**
  - `builder_gateway.rs:547-559` saves the lease only after `up::up`
    returns.
  - `socket.rs:204` SIGKILLs the child, so `up` cannot clean up.
  - `up.rs:254-266` can fail on `OpenStack::from_settings` before the
    delete.
  - `provision.rs:306-309` leaks the server when the create response JSON is
    bad.
  - Fix: write a pending lease before creating, send SIGTERM first, and
    reuse the compute handle for cleanup.
  Partly done: an unreadable create response now deletes the server.
  The gateway and socket cases remain; they are bounded by the worker TTL
  and the reaper.
- [x] **Leases stuck in `DispatchUnknown`/`Dispatching` are never reconciled**
  (`github_leases.rs:351-358`, `:942-960`). Expire them, and look the run up
  by its `job_id` input.
- [x] **`claim` marks a lease `Claimed` before the mesh keys exist**
  (`github_leases.rs:488-504`). If `mesh_assignment` fails, the runner can
  never claim and idles until the TTL. Build the assignment first, or roll
  back.

### Server: security

- [x] **The control socket forwards everything except three actions**
  (`socket.rs:96-106`). A client can start a second, never-ending
  `autoscale` that races the real one on `state.json` (no lock). It can also
  run `reap`, `down --force` on pool workers, and `__builder-*`. Switch to an
  allowlist and take a flock in `autoscale::run`.
- [x] **`--ssh-key` is validated client-side only.** `up.rs:70` takes it raw
  into authorized_keys, so a raw socket client can inject key options.
  Validate it with `valid_extra_public_key`, as the lease path does
  (`github_leases.rs:233-243`).
- [x] **Ad-hoc `up` has no cost limits.** Any `--flavor` and any `--disk` are
  accepted. The `adhocMax` check-then-create has no lock, so concurrent `up`
  calls overshoot it (`up.rs:102-143`). Add per-profile allowlists or caps
  and a flock.
- [x] **JWKS cache fails closed on a GitHub outage.**
  - A cache older than 1 h counts as empty, so if the refetch fails every
    claim fails.
  - A bogus `kid` burns the 60 s refresh slot.
  - The curl call (up to 30 s) runs under the global mutex
    (`github_oidc.rs:124-152`).
  - Fix: serve stale keys on error, refetch only for an unknown `kid`, and
    fetch outside the lock.
  - Add tests: `github_oidc.rs` has none.

### Web console

- [x] **`/v1/ui/updates` WebSocket has no authentication, only an Origin
  check** (`src/server/web.rs:154-163`). It leaks job and inventory change
  pings and has no connection cap. Each socket stats every 250 ms. The
  built-in mTLS nginx limits exposure, but an external-origin proxy setup
  does not. Authenticate it like the log sockets (first-message token),
  send the token in `onopen` (`src/web/app.js:3329`), and add a semaphore.
- [x] **Worker creation is a single blocking request of up to 900 s**
  (`app.js:2954`, `web.rs:855`). Proxies cut it off, the UI shows "Could not
  create the worker" with **Try again**, and the retry creates a duplicate.
  The 900 s `timeout --kill-after` can also kill `rworker up` mid-provision.
  Make create asynchronous (202 + follow inventory and events), or at least
  replace the blind retry with "may still be created".
  Done: the console starts creation in the background and follows it
  through the inventory, including across a page reload.

### Client

- [x] **`exec --fetch` failures are ignored.** The exit status stays the
  command's `rc`, then the worker is deleted, so the artifact is gone
  (`src/cmd/exec.rs:243-273`). Exit non-zero, and honour
  `--keep-on-failure` for fetch failures.
- [x] **SIGTERM is swallowed during `exec` / `ssh --create --rm`.** The trap
  catches it, but `Command::status()` blocks on ssh, which never gets the
  signal (`exec.rs:152`, `:220`; `up.rs:411-418`). Wait with `try_wait` plus
  `signals::pending()`, kill the child, then run `Cleanup`.
- [x] **Ctrl-C during `up` leaks the worker or lease.** No signal trap in
  `hosted_up` or the OpenStack path (`up.rs:260-414`, `:760-800`). Trap, poll
  `pending()`, and cancel the lease before exiting 130.
  Done: CI leases are cancelled and OpenStack workers deleted on
  Ctrl-C/SIGTERM.
- [x] **`exec` creates `Cleanup` too late.** `need("ip")?` and `ssh_opts` run
  before `signals::trap()` and `Cleanup::new` (`exec.rs:132-153`).
- [x] **`sync NAME SRC --wait` syncs into `~/--wait`, with `--delete`.**
  `take_wait` stops scanning after the target (`src/cmd/files.rs:186-214`).
- [x] **`sync` has no guard against an empty or `/` DEST**
  (`files.rs:319-343`). A relative SRC starting with `-` becomes an rsync
  option, because only `cp` adds a `./` prefix.
- [x] **MCP argument injection.** Worker names from the LLM are passed
  without `--`. For example, `prune(names=["--all"])` deletes every ad-hoc
  worker (`mcp/rworker-mcp.py:331`, plus inspect, down, extend, claim, topic,
  sync, cp and ssh). Reject names starting with `-`.

### Packaging

- [x] **No systemd hardening on any unit** (`nix/server-module.nix`,
  `nix/worker/control.nix`). This includes the public runner API, the web
  console (which holds the operator's SSH identity) and the builder gateway.
  Add a shared hardening attrset: `NoNewPrivileges`, `ProtectSystem=strict`,
  `ProtectHome`, `PrivateTmp`, `RestrictAddressFamilies`,
  `SystemCallFilter=@system-service`, an empty `CapabilityBoundingSet` and
  `ReadWritePaths`.
  Only `rworker-github-token` is sandboxed so far. The other units need
  `ReadWritePaths` and home access worked out and tested on a controller.
- [x] **`rworker-github-token` runs as root** and reads the App private key
  (`server-module.nix:841-858`). Set `User = cfg.user`.
- [x] **The lease image is not rebuilt when the rworker source changes.**
  The paths filter in `.github/workflows/lease-image.yaml:4-17` omits `src/**`,
  `Cargo.*` and `nix/package.nix`. Copy the list from `client-image.yaml`.
- [x] **Private identifiers in publishable files.** These are the default
  control host in `src/ctx.rs:82` and `src/text/usage.txt`, device and host
  names in test fixtures (`src/cmd/jobs.rs:1535`, `src/cmd/nix_cache.rs:702-732`),
  a personal username in `help-ssh.txt`/`help-cp.txt`, a private CI badge host
  in `README.md:14`, and a device name in `CHANGELOG.md:72` and
  `docs/nix-builders.md:189`. Use placeholders, and require `RWORKER_HOST`
  instead of defaulting it.
  Partly done: test fixtures and docs use placeholders. The default
  `RWORKER_HOST` stays until the Home Manager configuration sets
  `programs.rworker.controlHost`, since clients rely on the default.
  Done: the client has no default control host; `programs.rworker.controlHost`
  (Home Manager) and `services.rworker.controlHost` (NixOS, default the host
  name) set it.

## P2

### Server

- [x] Lease directories and `names/` symlinks are never pruned. Every reap,
  every inventory refresh (each 5 s) and every `profiles` call opens every
  `lease.json` (`github_leases.rs:697-711`, `server.rs`
  `add_disk_observations`).
- [x] No timeouts on `openstack` and `psql` subprocesses
  (`openstack.rs:133-135`, `autoscale.rs:41-56`). Add psql connect and
  statement timeouts.
- [x] One bad record or provider error blanks the whole inventory
  (`inventory.rs:83`, `:101`, `:191`). Skip and log the bad row.
- [x] Each route lookup creates a new Tailscale client: an OAuth token plus
  the full device list, and the full NetBird peer list
  (`worker_ssh.rs:330-357`, every 5 s from `up.rs:478`). Cache per pass.
- [x] `publish()` rewrites state, known_hosts and machines for every worker
  on every poll (`autoscale.rs:596`). Write only on change.
- [x] The lease `topic` fallback skips `metadata::clean`, so ANSI and
  control characters reach the TUI and web (`github_leases.rs:223-226`).
- [x] Workers with a missing `expires_at` skip the maximum-lifetime check
  (`reaper.rs:45`).
- [x] Wrap the large `serde_json::to_writer` calls in `BufWriter`
  (`inventory_cache.rs:147`, `event_history.rs:112`).
- [x] Ownership is self-asserted (`selection.rs:39-48`). If the socket is
  ever shared, derive the owner from `SO_PEERCRED`.
  Done: the control socket passes the peer account to the request, which
  may act only as that account (root, the service and the console excepted).

### Web console

- [x] The global `REQUESTS` semaphore (8, `try_acquire`) is shared by reads
  and long mutations, so two tabs or a create in flight give "Console is
  busy" (`web.rs:20`, `:389`). Queue briefly, or split the read and mutation
  limits.
- [x] Ctrl+K inside the SSH terminal opens the palette and also reaches the
  shell (`app.js:3254-3259`). Skip it inside `.xterm` or while the terminal
  dialog is open.
- [x] The Jobs view never refreshes workers, so deleted workers still offer
  SSH, extend and delete (`app.js:1563-1568`, `:3336`).
- [x] WebSocket reconnect problems (`app.js:2371`, `:3340`, `log_stream.rs`):
  - it is a fixed 5 s retry loop that never shows the cause (auth, busy,
    job ended);
  - a finished job respawns `logs --follow` every 5 s forever;
  - there is no heartbeat watchdog.
  - Fix: add close codes (4401, 4503, ended) and backoff, and stop for
    finished jobs and retired workers.
- [x] The SSH terminal is killed by ✕ or Esc without confirmation, has no
  reconnect, gives a vague error for 503/403, and fails silently when xterm
  did not load (`app.js:2007-2090`). Add a `cancel` handler on the dialog and
  guard `openTerminal` against re-entry.
- [x] `request()` has no timeout, so a hung fetch leaves `loading = true`
  forever and refresh stops while the status still says "Live"
  (`app.js:143-166`). Add an AbortController.
- [x] Every validation error is "Invalid request." (`web.rs:23`, `:333`).
  Return per-field messages and mirror the name regex client-side.
- [x] Log rendering becomes O(buffer) per chunk once the 256 KB window is
  full. The filter re-renders on every keystroke with no debounce
  (`app.js:2207-2248`, `:2298`, `:2366`).
- [x] "Download log" and "Copy log" only give the tail, without saying so
  (`app.js:1533`, `:2318`). Label them, or add a full-log download route.
- [x] A failed profile fetch in the create form falls back silently to a
  free-text field. The global `currentAction` races across awaits
  (`app.js:2805-2822`).
- [x] Nested interactive controls in event rows: a `role=button` div
  contains a `<button>` (`app.js:1113-1124`).
- [x] Workers are polled every 5 s despite the push channel, and the response
  has no ETag (`app.js:3447`, `web.rs:253` `no-store`). Reuse the
  `/v1/workers` ETag logic, and poll only as a fallback.
- [x] Assets are served `no-cache` with no ETag and no compression, about
  740 KB per load including 489 KB of xterm.js (`web.rs:235-251`). Add asset
  hashes or ETags, a `CompressionLayer`, and lazy-load xterm.
- [x] Search runs `JSON.stringify(row)` per row per keystroke with no
  debounce (`app.js:533`, `:3432`).
- [x] `authorized()` reads the token file synchronously on every request, on
  a current-thread runtime (`web.rs:297`, `inventory_api.rs:17`). Cache it by
  mtime.
- [x] The "Authelia" session message names a deployment detail
  (`app.js:156`). Make it generic.

### Client and TUI

- [x] Worker-name abbreviation resolves the wrong position for
  `setup nix <sub> NAME` and `logs topic:… NAME` (`src/main.rs:228-246`).
  Add tests for `resolve_args`.
- [x] `prune NAME` always passes `--force`, so it deletes other owners'
  workers that `down` would refuse (`src/cmd/inspect.rs:255-292`).
- [x] Log redaction misses `AWS_SECRET_ACCESS_KEY`, `SECRET=`, `private_key`,
  `credentials` and `PASS=` (`src/cmd/log_cache.rs:549-555`). Add patterns
  and tests.
- [x] `jobs.sh` problems:
  - `$!` is the `while read` subshell, so `tail -f` leaks on the worker after
    `logs -f`;
  - a missing log file aborts `logs` for all jobs under `set -e`;
  - `--lines` or `--name` given as the last argument hits "unbound variable".
- [x] `write_state` is not atomic and runs from read paths (`worker_ip`), so
  concurrent readers can see torn JSON (`src/state.rs:185-194`, `:373`,
  `:401`). Use temp file + rename.
- [x] `known_hosts` per-name lines are never removed (`state.rs:445-542`).
- [x] The job-cache operator check is skipped on the control-socket path
  (`src/cmd/jobs.rs:781-787` vs `:761-768`).
- [x] `logs -f` respawns re-print the last N lines each time
  (`jobs.rs:1176-1190`). Use `--lines 0` on respawn.
- [x] In the TUI, `N` (push the Nix cache credentials) and `K` (reissue the
  niks3 token) act on any worker without confirmation
  (`src/tui/app.rs:1378-1391`).
- [x] The TUI log preview reverses lines that were already queued
  (`app.rs:893-905`).
- [x] `down --force NAME` treats `--force` as the name (`simple.rs:25`).
- [x] `connect()` ignores the `wait_for_ssh` result (`up.rs:991`).
- [x] Flags given without a value exit 1 with no message (`exec.rs:85`,
  `simple.rs:113`, `jobs.rs:31`).
- [x] `RWORKER_PROBE_TIMEOUT=inf` panics in `Duration::from_secs_f64`
  (`state.rs:320`).
- [x] Consider making the push of local Nix `access-tokens` opt-in for
  `exec`.
  Decided: keep pushing them by default.

### Packaging, CI and integrations

- [x] Secret path options aren't checked against the Nix store:
  `settingsFile`, `web.tokenFile`, `web.identityFile`,
  `logCache.identityFile`, `api.https.certificateKeyFile` and
  `builderClient.identityFile`. Add one `notInStore` helper.
  Settings files are exempt: deployments generate them into the store and
  they only name the credential files.
- [x] The module never asserts that `cfg.user` and `cfg.group` exist. Also
  assert that `githubActions.serverName != gitlabCi.serverName`.
- [x] Units with `Restart=on-failure` use the default 100 ms `RestartSec`, so
  one bad config leaves them permanently failed. Set `RestartSec = "5s"`.
- [x] Pin third-party actions by digest (`docker/*` in a job with
  `packages: write`, `dtolnay/rust-toolchain`, `Swatinem/rust-cache`). Add
  `helpers:pinGitHubActionDigests` to Renovate.
- [x] Renovate `lockFileMaintenance` and `nix-flake-lock.yaml` both update
  `flake.lock` on Mondays. Keep one.
- [x] Shellcheck every `*.sh` (`exec-job.sh`, `ssh-job.sh`,
  `job-log-export.sh`, `scripts/`, `tests/`). Run ruff on `scripts/`, `mcp/`
  and `tests/`.
- [x] CI never builds `--no-default-features` (without `web`).
- [x] `ls --no-icons` is missing from `spec.txt`, `help-ls.txt` and the
  completions. `values interval` appears twice in `spec.txt` (lines 73 and
  203). Extend the consistency test to scan the dispatch for `"--` literals.
- [x] Home Assistant integration:
  - it never warns on the first connect failure;
  - the reconnect delay resets after every snapshot, so a flapping server
    gets a reconnect every second;
  - `hacs.json` lacks a minimum `homeassistant` version;
  - check for a missing `CONFIG_SCHEMA` with hassfest;
  - it accepts plain `http://` URLs while sending the bearer token.
- [x] The MCP `exec` tool parses `rworker jobs` text output. Use start plus
  wait instead. The MCP tests fake the whole SDK, so the real import path is
  never checked.
- [x] `scripts/github-job-agent.py`:
  - it passes the full environment, which still holds the gateway key and
    the OIDC token, to `nix-daemon`;
  - it doesn't validate `public_key` from the assignment as a single
    `ssh-*` line.

## P3

### Docs

- [x] `docs/development.md:9` and `docs/nix.md:9` say a plain
  `nix flake check`. Add `--option allow-import-from-derivation true`.
- [x] Add a reference for the server module options (autoscaler,
  autoscalers, logCache, reaper, operatorKeys).
- [x] `docs/nix.md` should list all flake outputs.
- [x] Document the ~25 client `RWORKER_*` variables.
- [x] Document that `web.proxyUser` trusts `Remote-User`. The proxy must
  overwrite the header, and the 0660 socket is reachable by its group.
- [x] `-n` means lines, interval or dry-run depending on the action. Note it
  in the help, or drop the ambiguous short flags.
  Documented in `docs/usage.md`.

### Dead code and hygiene

- [x] Remove or port the dead `tests/server-parity/*` scripts that need the
  removed Python oracle, along with `examples/reaper-parity.rs` and the stale
  `SERVER-PARITY.md`. Wire `tests/completions.py` into CI.
- [x] Add `__pycache__/` and `*.pyc` to `.gitignore`.
- [x] `server-module` is evaluated twice (`packages` and `checks` in
  `flake.nix`). Drop `nixbot.toml` if nixbot is retired.
  `nixbot.toml` stays: nixbot is still in use.
- [x] Rename the leftover nixbot markers (`NIXBOT-WORKER-HOSTKEY`,
  `nixbot-worker` metadata) in one coordinated change.

### Structure and tests

- [x] Split `src/web/app.js` (3480 lines) into ES modules: net, logs, views,
  forms, palette and terminal. Unify the duplicate log viewer code
  (`app.js:1448-1546` vs `:2287-2330`) and the table builders. Add JS tests.
- [x] Replace the web console's three timers and two sockets with one
  authenticated, typed event channel plus an ETag resync.
- [x] Split `src/tui/app.rs` (2241 lines) into keys, messages, mouse and
  prompt modules, and unit-test the state transitions.
- [x] Derive the `up` and `exec` flag lists from `help::flags` instead of
  maintaining four copies (`exec.rs:69`, `up.rs` ×2, `spec.txt`).
- [x] Use the `base64` crate instead of the two hand-rolled encoders
  (`simple.rs:721`, `tui/app.rs:1842`). Deduplicate interval parsing
  (`ls.rs`, `watch.rs`, `tui/mod.rs`).
- [x] Parse `cmd_logs` arguments once into a struct (`jobs.rs:292-530`).
- [x] Put `Pool` behind a `Compute` trait so the autoscale reconcile loop can
  be tested with a fake. Merge the duplicated boot-timeout and delete logic
  in `reap_command` and `autoscale`.
- [x] Missing tests:
  - `provision::create` cleanup;
  - `github_leases::claim`, `agent_update` and `reconcile`;
  - `builder_gateway::session`;
  - `exec` fetch and cleanup;
  - `take_wait`;
  - `nix_cache::push`;
  - TUI key handling;
  - `jobs.sh` follow, ps and wait. Run these via `bash -s` as in production.
- [x] Consider a `server` cargo feature so the client binary drops the
  controller code (axum, ring, autoscaler).

### Minor

- [x] Web console accessibility:
  - single-letter shortcuts need an off switch (WCAG 2.1.4);
  - tabs and palette ARIA (`aria-controls`, tabpanel, combobox,
    `aria-expanded`);
  - 44 px touch targets on `pointer: coarse`.
- [x] Web console state:
  - `lock()` leaves log text and caches in memory;
  - `refreshJobs()` has no in-flight guard;
  - `eventKind` crashes on events without a `kind`;
  - `rowCache` and `tableCache` are never pruned;
  - a failed topic edit is not rolled back.
- [x] Tighten the CSP: drop `style-src-elem 'unsafe-inline'` with a nonce or
  hash, and set the security headers in one layer.
- [x] Server odds and ends:
  - `github_agent_api.rs:136` doesn't unlink a stale socket before bind;
  - the per-lease flock is held across `backend.status` and mesh calls;
  - `http.rs:50` allows plain http;
  - temporary `known_hosts.<id>` files can be left behind;
  - a corrupt `events.json` breaks `update` forever.
- [x] Client odds and ends:
  - overlay probes run sequentially (`state.rs:393`);
  - TUI `pump` reads unbounded lines;
  - `draw_text_content` refilters up to 20k lines per frame;
  - completion refreshes have no single-flight lock;
  - the `log-ssh/` ControlPath can pass the socket path limit;
  - a builders line breaks on identity paths with spaces;
  - `exec-job.sh` fails silently when the job name is taken.
- [x] Packaging odds and ends:
  - `PermitListen 127.0.0.1:*` for the relay accounts;
  - `limit_req` on the public runner endpoint;
  - workers open SSH on every interface;
  - the lease image hardcodes 4 build users;
  - `gl-linux-x64` runs an unpinned `apt-get install nix-bin`;
  - Home Assistant: `update_entity` raises `NotImplementedError`, services
    have no translations, and there is no reconfigure step.
  Done: `limit_req`, build users, Home Assistant. By design: the
  `PermitListen` wildcard (the job agent asks for a dynamic port) and SSH on
  every interface (needed without an overlay). The `apt-get` install is not
  in this repository.
