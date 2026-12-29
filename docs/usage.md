# Usage

`rworker help` prints the overview and `rworker help ACTION` (or
`rworker ACTION --help`) the details of one action; this page explains the
concepts they share.

## The control host

rworker does not talk to OpenStack itself. It runs `rworker ACTION ...` on
the control host over SSH (one shared connection, kept for ten minutes) and
keeps what it learns in `$XDG_STATE_HOME/rworker` (default
`~/.local/state/rworker`): one state file per worker, the pinned host keys
(`known_hosts`) and the last `ls` answer for the completions.

## Worker lifecycle

Use `rworker profiles` to list the configured profiles. Select one with
`--profile` on `up`, `exec`, or `ssh --create`.

- `up` creates an ad-hoc worker and waits until it answers (usually 1-4
  minutes); `--ssh` logs in right away, `--json` prints it for scripts.
- `extend NAME --ttl 2h` moves the expiry; `down NAME` deletes it; `prune`
  deletes several (by default your own).
- An ad-hoc OpenStack worker still in use when it expires stays until it
  has been idle for an hour, up to its maximum lifetime.
- Always pass `--topic` (what it is for) and `--agent-id` when you create
  one; `claim NAME` takes a worker over when you reuse it.
- Give each job a `--topic` too: `start NAME --topic "release build" -- CMD`.
  `jobs`, the TUI and the web console show it. Agents should always set it.

[GitHub Actions workers](github-actions.md) use the `gh-aarch64` and
`gh-x86_64` profiles. Their default lease is 30 minutes, including time
spent in the GitHub Actions queue. At expiry the controller closes the
lease and cancels the workflow run. GitHub Actions and GitLab CI workers get
the same automatic Nix cache credentials, private input tokens and niks3
push token as OpenStack workers (`--no-credentials` or the narrower
`--no-nix-cache`, `--no-nix-auth`, `--no-niks3-token` leave them off).
[GitLab CI workers](gitlab-ci.md) offer both `gl-x86_64` and
`gl-x86_64-lease`, with the same 30-minute default including pipeline queue time.

## CI lease storage

GitHub Actions and GitLab CI workers encrypt lease storage by default.
Use the usual commands to start a worker, sync a source tree, or run a build.

```sh
rworker ssh --create --rm --profile gh-x86_64 --topic "interactive build"
rworker exec --profile gl-x86_64-lease --topic "Nix build" --sync .:src -- 'cd src && nix build'
```

Before accepting SSH, the runner agent creates a sparse file on the runner
disk, opens it as a LUKS2 block device, and mounts an ext4 filesystem.
The agent generates a new random key for every lease and gives it to
`cryptsetup` over stdin. The backing file is unlinked once the kernel
holds it open. After the last mount reference closes, the kernel removes
the mapping and its key.

The build user's home, `/tmp`, and `/var/tmp` are bind-mounted from this
filesystem. An overlay at `/nix` retains the runner's existing Nix store
as a read-only lower layer. New store objects and database changes go to
the encrypted upper layer. The runner needs at least 2 GiB free at setup.
The sparse volume is sized from free space with 1 GiB reserved and a
256 GiB cap.

Builds run in the original job and can use any KVM access the runner gives
the build user. The CI checkout, logs, uploaded artifacts, and runner swap
are outside the encrypted lease filesystem. Use the runner log to confirm
setup succeeded. Encrypted jobs report `rworker lease storage: encrypted
with LUKS2` before worker registration.

To opt out, set `RWORKER_UNENCRYPTED_PROFILES` in the workflow's GitHub
Actions repository variables or GitLab project's CI/CD variables. Use a
comma-separated list of the CI profile IDs below. Remove a profile from
the list to enable encryption for its next lease.

| Worker profile | CI profile ID |
| --- | --- |
| `gh-x86_64` | `linux-x64` |
| `gh-aarch64` | `linux-arm64` |
| `gl-x86_64` | `gl-linux-x64` |
| `gl-x86_64-lease` | `gl-linux-x64-lease` |

## Worker names

New GitHub Actions and GitLab CI workers use the same eight-character
suffix as OpenStack workers. Existing lease names stay valid. Use
`rworker inspect WORKER` or `rworker ls --json` to see the CI run or
pipeline ID, job ID, and links when available.

A name may be abbreviated: an exact name wins, then a unique prefix, then a
unique substring (`rworker ssh 3e19`). An ambiguous fragment lists the
matches. `USER@NAME` picks the login user; the default is `agent` on ad-hoc
workers this host created and yourself on all others. Workers this host has
not seen yet are looked up on the control host on first use.

## Worker kinds and pools

The control host tells workers apart by their OpenStack metadata, not their
names: `rworker-kind=adhoc` marks an ad-hoc worker (servers created before the rename carry it as `nixbot-worker`, which is still read), `rworker-pool=NAME` the
pool of an autoscaled one (each autoscaler sets it at creation, from
`poolName` or its `poolLabels.kind`). `ls` shows `adhoc` or the pool name as
KIND (`-o wide`); the reaper only ever deletes ad-hoc workers. Workers from
before this metadata fall back to their name prefix: `adhocPrefix`,
`poolPrefix` (nixbot's pool) and the optional `poolPrefixes` map
(prefix -> pool name).

Each worker shows the Nerd Font glyph of its image: the Glance image
property `rworker_icon` as a codepoint (`U+F0508`; Glance stores no 4-byte
UTF-8) and `rworker_label`, a display name, both set when the image is
published; without them, a glyph for its kind. JSON output carries
the kind, pool and label, never the glyph.

`rworker machines` lists workers and accepts the aliases `ls`, `nodes`, and
`instances`. Unique prefixes work too, for example `rworker lo` for `logs`
and `rworker no` for `nodes`. `rworker info` is an alias for `inspect`, and `flavors` is an alias for `profiles`.

## Worker account and job directory

Every worker has one login account, `rworker`, with a group of the same
name: OpenStack workers from images built on `nixosModules.workerImage`
(its `nix/worker/account.nix`) and GitHub and GitLab leases alike. An image
publishes the account as the Glance property `rworker_login_user`, and a
lease's agent reports it with its endpoint; the controller records it as the
worker's `login_user`, and the client, the log collector, the builder
gateway and `setup nix` log in with it. Workers from older images or leases
report none and keep their old account (`agent`, or `rworker-build` on
leases).

Jobs live in `/var/lib/rworker/jobs`, exported as `RWORKER_JOBS_DIR`: owned
by `rworker`, setgid and writable for the `rworker` group, so other
accounts in the group (the operator's own, `rworker.worker.jobMembers` on
NixOS images) read and write them too. The job tools fall back to
`~/.local/state/rworker/jobs` of the login account on workers without it.

## Jobs

`start NAME --name JOB -- 'COMMAND'` runs a command in the background on the
worker, `jobs NAME` lists them with their state, `logs NAME [JOB]` prints
their output and `logs -f` follows every job on every worker, with
lifecycle events and a periodic worker count on stderr.

Use `rworker jobs -w` to refresh the jobs table every five seconds, or
`rworker jobs WORKER -w -n 2` for one worker at a two-second interval.
Press `q` to quit or any other key to refresh immediately. With
`--json --watch` and redirected output, each refresh writes one JSON array
on its own line.

A control host can collect the operator’s registered logs every 30 seconds.
Set `services.rworker.logCache.operator` to the Unix account that already
has noninteractive SSH access to the workers. The collector logs into each
worker with its own account (see [Worker account and job directory](#worker-account-and-job-directory));
`services.rworker.logCache.workerUser` overrides that for every worker. The service keeps the files
in that account’s rworker state directory with private permissions. The
default limits are seven days from modification, 2 GiB total, and 32 MiB
per job. When space runs out it removes the oldest snapshots first.

Use `rworker logs WORKER [JOB] --cached` with the exact worker name, including
after the worker is removed. The control-host SSH connection must use the
same Unix account as the collector. Use one worker-login context for
both collection and cached reads. Set `RWORKER_LOG_CACHE_READ=1` to prefer
cached results for ordinary finite log reads and seed the TUI log preview.
Finite reads fall back to the worker on a cache miss. Following logs uses
the live worker connection.

To expose an existing worker log as a job, use
`rworker setup register-log-file WORKER JOB --log /absolute/path` and read it
with `rworker logs WORKER JOB`.

Each `rworker exec` run registers an implicit job called `exec`. Its
combined output is available to `rworker logs -f` while the worker is live.
The caller still receives stdout, stderr and the command's exit status.
A command that finishes before discovery can be read from the archive
when log archiving is enabled.

Use `rworker logs WORKER --redact` to mask common credential formats in
the local display, including labeled passwords, authorization headers, supported
tokens, URL passwords and private key blocks. This works with archived snapshots
and with `--follow`. The archive retains the original bytes. Automatic matching
can miss unrecognized or unlabeled secrets. Add an extra pattern with
`--redact-regex REGEX`.

For workers created on a control host with log archiving enabled, `exec`
streams output as usual and sends bounded verbatim tails of stdout and
stderr to the control host before deleting the worker. Read the retained
`exec` job with `rworker logs WORKER exec --cached`. The collector keeps up to
1,024 worker history records for 30 days from last observation.

## Lifecycle history

`rworker events` lists retained worker and job transitions from the controller.
Use `rworker events -w` to follow new entries, or add `--since-now` to skip the
backlog. The TUI's `E` view follows the same feed. Use `--json` for an array
when listing and newline-delimited JSON when watching.

The controller retains up to 8192 events for the configured log retention age.
It records worker events as inventory refreshes and polls job states every
three seconds when the log collector has a configured operator. The history
starts at activation and can miss transitions between observations.

## Terminal UI

The TUI and `rworker ls -w` follow worker inventory over a WebSocket on the
controller and fall back to polling if the connection drops. By default they
use the configured SSH control connection to reach the socket. To use mutual
TLS directly, set `RWORKER_API_URL` to the control host’s HTTPS origin and
supply curl client certificate options through `RWORKER_API_CURL_CONFIG`.

Run `rworker` in a terminal, or type `rworker tui` explicitly. The TUI is an interactive front end over the same actions, in the
spirit of k9s. The worker list refreshes in the background (`-n SECONDS`,
default 5) and shows your own workers with a dot and new ones with a `+`;
a strip below it gives the selected worker's owner, profile, addresses and
working directory.

- `Alt+Shift+Q` quits from any view.
- `J` toggles Jobs and Workers. Jobs shows running and registered jobs by
  default; a single worker's jobs (`⏎` on a worker) include its finished ones.
  `d` toggles completed and inactive jobs in either list.
- `h` shows or hides retired workers inline. Press Enter on a retired worker
  to view its retained logs.
- `⏎` opens the worker's jobs, `⏎` on a job follows its log; `l` follows
  all jobs of the worker, `L` all workers, `E` the lifecycle events.
- `s` logs in over ssh (the TUI comes back when the session ends), `i`
  inspects, `p` lists the job processes.
- `e`, `t`, `c` and `d` extend, retopic, claim and delete the worker (`d`
  asks first); `n` creates one, `X` prunes yours.
- In a log, scrolling up pauses it and `G` follows again; `/` filters
  lines, `w` wraps them.
- `:` runs any other action (`sync`, `cp`, `exec`, `setup`, ...) with
  its output in a view of its own; `?` lists all keys.

The TUI runs this program again for every list, stream and action, so it
behaves exactly like the commands and never waits on the network while it
draws.

## Agent looks

The agent that created a worker has an icon in its color before its name, in
the tables, the TUI, the events, the completions and the web console. Claude,
Codex, Antigravity, OpenCode and a few others are built in; a JSON file changes
them or adds your own:

```json
[
  { "id": "claude-team", "kind": "claude", "label": "Claude Team", "color": "#af87ff" },
  { "id": "helper", "label": "Helper", "icon": "U+F0AD", "color": "#48cdb9" }
]
```

| Field | Meaning |
| --- | --- |
| `id` | The name rworker records: what the AGENT column and `--agent` show |
| `kind` | The agent it is a variant of, whose icon and color it has unless set |
| `label` | Its name in the web console; the terminal keeps the `id`, which the filters take |
| `icon` | A Nerd Font glyph or its code point. The web console has only the glyphs of the built-in agents, and shows that of the `kind` for another |
| `color` | `#rrggbb`, the color of the icon |

The file is `RWORKER_AGENTS_FILE`, else `~/.config/rworker/agents.json`, else
`/etc/rworker/agents.json`. A value that is not valid is named on stderr and left
out. The web console reads the file of its service. In Nix:
`programs.rworker.agentLooks.agents` for the client and
`services.rworker.web.agentLooks.agents` for the console.

**Variants.** `up` and `claim` tell accounts of one agent apart by its
configuration directory: a Claude with `CLAUDE_CONFIG_DIR=~/.config/claude-team`
(or `~/.claude-team`) is recorded as `claude-team`, a Codex with `CODEX_HOME`
alike. `RWORKER_AGENT` overrides that. `agent:claude` still finds them all, and
without an entry of its own a variant looks like its agent.

**Off.** `RWORKER_AGENT_LOOKS=0`, or `agentLooks.enable = false` in Nix, shows
agents as plain names. `NO_COLOR` and `RWORKER_ICONS=0` work as everywhere.

## Environment

| Variable | Meaning |
| --- | --- |
| `RWORKER_HOST` | Control host (an SSH destination); required, there is no default |
| `RWORKER_KEY` | Public key file handed to new workers (default `~/.ssh/id_ed25519.pub`) |
| `RWORKER_USER` | Login user override |
| `RWORKER_AGENT_ID`, `CONCORD_AGENT_ID` | Agent id recorded on `up` and `claim` |
| `RWORKER_AGENT` | The agent recorded on `up` and `claim`, for a wrapper that says which one it is ([Agent looks](#agent-looks)) |
| `RWORKER_AGENTS_FILE` | Labels, icons and colors of agents ([Agent looks](#agent-looks)) |
| `RWORKER_AGENT_LOOKS=0` | Agents are plain names, without icons and colors |
| `RWORKER_ICONS=0`, `NO_NERD_FONTS` | No Nerd Font glyphs (creating agent, worker image); `ls --no-icons` for one call |
| `RWORKER_PROBE_TIMEOUT` | Seconds to wait for each overlay address (default 4) |
| `RWORKER_AWS_CREDENTIALS_FILE` | AWS credentials file `setup nix` (and `setup nix-cache`) reads its profiles from (else `AWS_SHARED_CREDENTIALS_FILE`, else `~/.aws/credentials`) |
| `RWORKER_SSH_CONTROL_MASTER=0` | No shared SSH connection to the control host |
| `NO_COLOR` | No colors, also not in help |
| `RWORKER_LOCAL=1` | Run the job commands on this machine instead of a worker, like `--local` |
| `RWORKER_JOBS_DIR` | Job directory the job manager uses (set on workers; `/var/lib/rworker/jobs`, else `~/.local/state/rworker/jobs`) |
| `RWORKER_LOG_CACHE_READ` | Prefer the retained log snapshot to a live read, as `logs --cached` does |
| `RWORKER_LOG_CACHE_IDENTITY` | Private key the log collector uses for worker SSH, kept apart from interactive SSH |
| `RWORKER_BUILDER_HOST` | Gateway host of `setup nix builder` without a worker name (default: the control host) |
| `RWORKER_BUILDER_HOST_KEY` | Base64 public host key line of that gateway (default: looked up in `known_hosts`) |
| `RWORKER_BUILDER_IDENTITY` | Private key of the local Nix daemon for that gateway (default `-`: the daemon's own) |
| `RWORKER_API_URL` | HTTPS origin of the control host's inventory API, for the TUI and `ls -w` over mutual TLS |
| `RWORKER_API_CURL_CONFIG` | curl configuration file with the client certificate options for `RWORKER_API_URL` |
| `RWORKER_UNENCRYPTED_PROFILES` | In CI: lease profiles that skip storage encryption (see the GitHub Actions and GitLab CI pages) |
| `RWORKER_TAILSCALE_PROXY`, `RWORKER_NETBIRD_PROXY` | Set in CI jobs with a mesh: proxy URLs to reach the overlay network ([CI mesh](ci-mesh.md)) |

On a controller the NixOS module's wrapper also sets `RWORKER_CONTROL_SOCKET`
(talk to the local control socket instead of SSH to the control host),
`RWORKER_CONTROL_SSH_COMPAT` (accept `rworker ACTION` over SSH),
`RWORKER_BUILDER_ARCHIVE` (read builder history from the controller) and
`RWORKER_LOG_ARCHIVE_LIMITS` (`DAYS:MIB:JOB_MIB` for the log archive). Home
Manager's `programs.rworker` sets the client ones as wrapper defaults; a
variable set by hand still wins. The controller's own services read further
`RWORKER_*` variables that the module sets; do not set them yourself.

## The short option `-n`

`-n` is not one option. It is a number of seconds for the refresh interval
(`ls -w`, `jobs -w`, `tui`), a number of lines for `wait`, and a dry run for
`setup` and `prune`. Spell out `--interval`, `--lines` or `--dry-run` in
scripts, so a changed meaning can never delete a worker.
