# Server module options

`nixosModules.default` provides `services.rworker`, the controller: the control
socket, the inventory refresher and read API, the reaper, the autoscalers, the
log cache and, optionally, the web console, the CI relays and the Nix builder
gateway. This page is the reference for the options that do not have a page of
their own. The web console is in [Nix](nix.md#web-console), the CI relays in
[GitHub Actions workers](github-actions.md) and [GitLab CI workers](gitlab-ci.md),
and the builder gateway in [On-demand Nix builders](nix-builders.md).

```nix
{
  imports = [ inputs.rworker.nixosModules.default ];
  services.rworker = {
    enable = true;
    settingsFile = "/run/secrets/rworker-settings.json";
    reaper.enable = true;
  };
}
```

## Rules for every option

- Options that name a secret file take a path **at runtime** (a secret
  provisioned by sops-nix, agenix or similar). The module refuses
  `web.tokenFile`, `web.identityFile`, `logCache.identityFile`,
  `api.https.certificateKeyFile` and `builderClient.identityFile` when they
  point into the Nix store, which everyone can read. Settings files
  (`settingsFile`, `autoscaler.settingsFile`, `autoscalers.<name>.settingsFile`)
  may be generated into the store, as long as they only name the credential
  files instead of holding credentials.
- The module does not create accounts. `user` and `group`, and the accounts of
  the autoscalers, must exist in `users.users` and `users.groups`; an
  assertion names the missing one.
- Units that restart on failure wait five seconds between attempts.

## Core

| Option | Default | Meaning |
| --- | --- | --- |
| `enable` | `false` | The control socket (`/run/rworker-control.sock`), the inventory services and the local client |
| `package` | the flake's package | Package providing the client and the server |
| `settingsFile` | none | Runtime JSON settings of the controller. The service user must be able to read it and the credential files it names |
| `user` | `rworker` | Existing account under which control requests run |
| `group` | `rworker` | Existing group whose members may submit control requests (they can use the socket) |

## `reaper`

Deletes expired ad-hoc workers every minute, and notes the reason for the
worker-deleted event.

| Option | Default | Meaning |
| --- | --- | --- |
| `reaper.enable` | `false` | Run the reaper timer |
| `reaper.dryRun` | `false` | Report what it would delete without changing workers |

## `autoscaler` and `autoscalers`

An autoscaler keeps a pool of build workers sized to the demand it reads from
its settings file. `autoscaler` configures one pool and keeps its legacy
defaults (account and unit named after nixbot); `autoscalers` configures any
number of named pools. Both run `rworker server SETTINGS autoscale` as a
service that restarts on failure.

| Option | Default | Meaning |
| --- | --- | --- |
| `autoscaler.enable` | `false` | Run the legacy single autoscaler |
| `autoscaler.settingsFile` | none | Runtime JSON settings of the pool |
| `autoscaler.user`, `autoscaler.group` | `nixbot` | Existing account and group of the service |
| `autoscaler.unitName` | `nixbot-autoscaler` | Systemd unit name. It must differ from every name in `autoscalers` |
| `autoscaler.description` | `Autoscale the nixbot worker pool` | Unit description |
| `autoscaler.webConsoleAccess` | `true` | Authorize the console key on new pool workers (needs `web.operator`, `web.identityFile` and `web.publicKeyFile`) |
| `autoscalers.<name>.settingsFile` | none | Runtime JSON settings of this pool |
| `autoscalers.<name>.user`, `.group` | `rworker` | Existing account and group of the service |
| `autoscalers.<name>.description` | `Autoscale the <name> worker pool` | Unit description |
| `autoscalers.<name>.webConsoleAccess` | `true` | As `autoscaler.webConsoleAccess` |

The attribute name is the systemd unit name.

```nix
services.rworker.autoscalers.circus-autoscaler = {
  settingsFile = "/run/secrets/circus-pool.json";
};
```

## `hardening`

Every unit of the module runs sandboxed: no new privileges, no capabilities,
read-only system and home (the SSH identity files below `/home` stay readable),
private `/tmp` and `/dev`, `@system-service` system calls, IP, Unix and netlink
sockets only. Each unit may write its own state, cache and runtime directories
and the paths it needs: the inventory directory, the event directory, the lease
and builder state, and the operator's `~/.local/state`. The units that call the
OpenStack client get a cache directory below `/var/cache` (`XDG_CACHE_HOME`).
`MemoryDenyWriteExecute` is not set: the OpenStack client is Python with cffi.

| Option | Default | Meaning |
| --- | --- | --- |
| `hardening.enable` | `true` | Apply the sandbox; turn it off to rule it out when a unit cannot write a path |
| `hardening.readWritePaths` | `[ ]` | Further writable paths for every unit. List the `stateDir` of the settings files (known-hosts files, the creation lock) and of every autoscaler |

## `logCache`

Collects the job logs of the operator's registered workers into a size and age
limited archive on the controller, and observes job lifecycle events for the
web console. It is enabled by setting `logCache.operator`.

| Option | Default | Meaning |
| --- | --- | --- |
| `logCache.operator` | `null` | Unix account that collects and reads the logs. It needs pinned SSH access to its workers without an interactive agent. Setting it enables the collector timer and the event service |
| `logCache.identityFile` | `null` | Dedicated worker SSH private key on the controller |
| `logCache.workerUser` | `null` | Remote login to collect as, when jobs run under another account |
| `logCache.retentionDays` | `7` | Maximum age, counted from the log's last modification |
| `logCache.maxMiB` | `2048` | Maximum total size of retained logs |
| `logCache.maxJobMiB` | `32` | Maximum retained tail per job (1 to 256, at most `maxMiB`) |

## `operatorKeys`

Lets one operator reach workers created from any of their devices, for example
a phone's CI lease, with the keys of their workstations.

| Option | Default | Meaning |
| --- | --- | --- |
| `operatorKeys.owner` | `null` | Operator whose devices' workers (owner `OPERATOR@DEVICE`) also accept `publicKeys` |
| `operatorKeys.publicKeys` | `[ ]` | SSH public keys authorized, without agent, port or X11 forwarding, on those workers, so `jobs`, `logs` and `ssh` work from any of the operator's workstations |

Both must be set for the keys to take effect. The key list goes into the Nix
store: only put public keys in it.

## Other groups

| Group | Page |
| --- | --- |
| `api.https`, `web.*` | [Nix](nix.md#control-host-inventory-api) |
| `githubActions.*`, `gitlabCi.*` | [GitHub Actions workers](github-actions.md), [GitLab CI workers](gitlab-ci.md) |
| `builderGateway.*`, `builderClient.*` | [On-demand Nix builders](nix-builders.md) |
