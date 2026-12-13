# Nix

## Flake outputs

```sh
nix build github:pschmitt/rworker               # the client with its completions
nix run github:pschmitt/rworker -- help
nix develop                                     # cargo, clippy, rustfmt, cargo-deny, the harness's tools
nix flake check --option allow-import-from-derivation true   # unit tests, inventory API, MCP test
```

The `hydraJobs` output imports from a derivation, so a plain `nix flake check`
stops before it builds the checks. Add the option, and run it on a build host.

Every system output exists for x86_64-linux and aarch64-linux.

| Output | What it is |
| --- | --- |
| `packages.<system>.rworker` (also `default`) | The client, with the server and the completions |
| `packages.<system>.rworker-mcp` | The MCP server (also `rworker.mcp`) |
| `packages.<system>.client-image` | The [OCI client image](oci-client.md) |
| `packages.<system>.lease-image` | The image the GitHub Actions and GitLab CI lease jobs run in |
| `packages.<system>.server-module` | The evaluation check of the server module, as a package |
| `apps.<system>.default` | `rworker` for `nix run` |
| `checks.<system>.*` | `rworker` (unit tests), `server-module`, `inventory-cache`, `github-leases`, `github-app-token`, `hm-module`, `mcp` and `worker-control` |
| `devShells.<system>.default` | cargo, clippy, rustfmt, cargo-deny, nixfmt, statix and the test tools |
| `formatter.<system>` | `nixfmt` |
| `nixosModules.default` | The controller, `services.rworker` ([options](server-module.md)) |
| `nixosModules.workerImage`, `workerControl`, `workerImageOpenStack` | The [worker image](images.md) and the units that join it to a controller |
| `nixosConfigurations.rworker` | The OpenStack worker image |
| `homeModules.default` (also `rworker` and `homeManagerModules.default`) | The [Home Manager module](#home-manager-module) |
| `overlays.default` | Adds `pkgs.rworker` |
| `hydraJobs` | `packages` and `checks` of both systems, for the CI builders |
| `circus.consumerBuilds` | What the Circus builder builds for the consuming NixOS configuration |

The package is built with [crane](https://github.com/ipetkov/crane): its
dependencies are a derivation of their own, so source changes and version
bumps reuse them from the cache.

## Package options

```nix
pkgs.rworker.override {
  extraRuntimeInputs = [ pkgs.hostname ];   # tools ahead of openssh on its PATH
  sshControlMaster = false;                 # no shared control-host connection
}
```

`sshControlMaster = false` is for systems whose state paths are too long for
an OpenSSH control socket (Android app storage); it sets
`RWORKER_SSH_CONTROL_MASTER=0` in the wrapper.

## Home Manager module

```nix
{
  imports = [ inputs.rworker.homeModules.default ];
  programs.rworker = {
    enable = true;
    controlHost = "control.example.com";
    publicKeyFile = "/home/alice/.ssh/id_ed25519.pub";
    nixCache.awsCredentialsFile = "/run/user/1000/secrets/nix-cache-aws";   # read-only key
    mcp.enable = true;
    aliases = [ "rk" ];
  };
}
```

The settings become defaults in the client's wrapper, so they apply
however it is started, and an environment variable set by hand still wins.
`programs.rworker.finalPackage` and `programs.rworker.mcp.finalPackage` are
the configured client and MCP server, for MCP client configurations. The
completions come with the package (`share/zsh/site-functions`,
`share/bash-completion`).

## MCP server

`rworker-mcp --rworker PATH` serves the actions as MCP tools over stdio, on
top of the client, so state and pinned host keys are shared.

Use `setup_nix_upload_blob(name, files, store_name)` to import files from
the MCP host into a worker's Nix store. `setup_nix` handles cache access and
authentication. `setup_nix_builder` includes the required `ssh_config` for
hosted builders.

`exec` runs a registered job on an existing worker and can return while the
job is still running. `exec_ephemeral` creates a worker, syncs inputs, runs a
command, fetches outputs and cleans up. `ssh` runs a one-off command over pinned
SSH. `cp` copies files and directories in either direction.

`ls`, `jobs` and `events` accept `watch_seconds`, and `logs` accepts
`follow_seconds`. These calls return bounded results when the watch ends.
`image_create` and `image_upload` run on the MCP host and require the same
Nix and OpenStack setup as the CLI. Interactive terminals, SSH forwarding,
and controller service operations use the CLI.

Restart or reconnect the MCP client after updating to pick up the tool
definitions.

### Control-host inventory API

The control service refreshes inventory five seconds after each successful or
failed provider read. CLI and API readers share this snapshot. After a
control mutation or `rworker ls --fresh`, the refresher starts another
provider read. An unavailable or older-than-30-second snapshot returns an error.

The read API accepts `GET /v1/workers` and `GET /v1/workers/{name}`.
The responses are the worker array and a single worker object respectively.
Responses include an `ETag` for conditional reads and
`X-Rworker-Inventory-Age-Ms` for freshness. A missing worker returns 404.
A missing or invalidated snapshot returns 503 until the next successful refresh.

`/v1/workers/events/ws` upgrades to a WebSocket and sends the current worker
array followed by changed arrays. It uses the same authentication and inventory
snapshot as the read API.

```sh
curl --unix-socket /run/rworker-inventory-api/http.sock http://localhost/v1/workers
```

To expose the API on a private network, set `services.rworker.api.https` with
`serverName`, `listenAddress`, `certificateFile`, `certificateKeyFile`, and
`clientCAFile`. The certificate paths refer to runtime files on the server.
Use a dedicated client CA whose certificates are issued only to API clients.
nginx verifies the client certificate and has access to the read API socket.
The TUI can use this HTTPS endpoint or its existing authenticated control connection.


## CI worker relays

`services.rworker.githubActions` and `services.rworker.gitlabCi` configure
the HTTPS agent API, SSH relay, and lease reaper. See
[GitHub Actions workers](github-actions.md) and
[GitLab CI workers](gitlab-ci.md) for provider settings.

## On-demand Nix builders

The NixOS module can provision workers on demand through a stable SSH gateway.
See [On-demand Nix builders](nix-builders.md) for gateway and client options.


## Web console

For an independently configured HTTPS reverse proxy, set `web.origin` to its
exact public origin and proxy the Unix socket with authentication on all routes.
To reuse the proxy session for one operator, set `web.proxyUser`. The proxy must
strip any incoming `Remote-User` header and replace it with the identity from its
own authentication check. The controller trusts that header completely: a
client that reaches the socket without the proxy can name itself the operator.
The socket is mode 0660, so every member of its group (`rworker-inventory-api`,
or `services.rworker.group` without `api.https`) can do that. Keep the group
down to the proxy and trusted local accounts. Optionally set `web.signOutUrl` to the sign-out page
of the identity provider. If you configure your own reverse proxy, enable
WebSocket upgrades on `/v1/ui/follow/` and `/v1/ui/updates` for live logs and
inventory notifications. The interactive SSH terminal also uses the
`/v1/ui/follow/` WebSocket location, and its page is served at `/terminal`
(loaded in a frame): a proxy that only forwards known paths must forward `/`,
`/terminal`, `/assets/` and `/v1/ui/`.
Set `web.identityFile` and `web.publicKeyFile` to the controller’s SSH key pair.
New OpenStack, GitHub Actions, and GitLab CI workers owned by the configured
`web.operator` receive
the console public key alongside the caller’s key, including when created from
the CLI. The console key added this way disables SSH forwarding and user RC files.

Standard builds include the console through the default Cargo feature `web`,
which is part of the default feature `server` (the controller itself).
To omit the console, build with
`cargo build --no-default-features --features server` or use the Nix package
override `pkgs.rworker.override { web = false; }`. To build the client alone,
without any controller code, build with `cargo build --no-default-features` or
use `pkgs.rworker.override { server = false; }`; the flake offers it as
`packages.<system>.client`. `rworker server ...` then reports that the build
has no server.

Enable the console on a controller that already has `services.rworker.api.https`
configured. The browser uses the same HTTPS listener and client certificate as
the inventory API. The operator console also requires a separate access token.

```nix
services.rworker.web = {
  enable = true;
  operator = "operator";
  tokenFile = "/run/secrets/rworker-web-token";
  publicKeyFile = "/run/secrets/rworker-operator.pub";
};
```

Generate a random token, for example with `openssl rand -hex 32`, and store it
in the runtime file. Make the file readable by the configured operator. That
account needs a working SSH identity for the workers it manages. All console
actions run with the account's existing rworker permissions.

Open the configured HTTPS hostname in a browser with its client certificate,
then enter the operator token. The console provides workers and history, job
management, profiles, events, inspection, process lists, and optionally redacted
logs. Follow streams over a WebSocket and sends updated archive snapshots when
the controller cannot follow a worker directly. Open **SSH** from a live
worker’s detail page to start an interactive terminal using the console’s
operator identity. The worker must authorize that identity’s public key.
The console can also copy an SSH command or a Nix builder
entry. Use the CLI for local file transfers and image workflows.

The HTML, styles and scripts are embedded in the rworker binary and the browser
loads them from the controller.

### Sign-in with OpenID Connect

The console can sign people in itself, so it needs no authenticating reverse
proxy in front of it. It is a confidential client of an OpenID Connect
provider (Kanidm, Keycloak, Authentik, ...) and uses the authorization code
flow with PKCE (S256), `state` and `nonce`, with the endpoints found at
`<issuer>/.well-known/openid-configuration`. The ID token is verified against
the provider's keys (ES256 and RS256, among others), its issuer, audience,
expiry and nonce.

Register the console at the provider as a confidential client with:

| Setting | Value |
| --- | --- |
| Redirect (callback) URL | `https://control.example.com/auth/callback`: the public console origin (`RWORKER_WEB_ORIGIN`) plus `/auth/callback`. It is never derived from the `Host` header |
| Scopes | `openid`, `profile` and, for group checks, a scope that puts the group names in the `groups` claim (Kanidm: `groups_name`) |
| Client authentication | the client secret, in the HTTP Basic header (`client_secret_basic`) |
| Signing algorithm | ES256 (Kanidm's default) or RS256 |
| Logout (optional) | If the provider lists an `end_session_endpoint`, the console sends the browser there with `client_id` and `post_logout_redirect_uri=https://control.example.com/auth/signed-out`; register that URL where the provider requires it |

The controller reads these environment variables. Setting
`RWORKER_WEB_OIDC_ISSUER_URL` turns sign-in on. The NixOS module sets them from
`services.rworker.web.oidc` (below).

| Variable | Meaning |
| --- | --- |
| `RWORKER_WEB_OIDC_ISSUER_URL` | Issuer URL, for example `https://id.example.com/oauth2/openid/rworker`. HTTPS, or plain HTTP to the local host |
| `RWORKER_WEB_OIDC_CLIENT_ID` or `RWORKER_WEB_OIDC_CLIENT_ID_FILE` | The client ID, or a file holding it |
| `RWORKER_WEB_OIDC_CLIENT_SECRET_FILE` | File holding the client secret. The secret itself never goes into an environment variable or an argument |
| `RWORKER_WEB_OIDC_ALLOWED_USERS` | Users (the ID token's `preferred_username`) who may use the console, separated by commas or spaces |
| `RWORKER_WEB_OIDC_ALLOWED_GROUPS` | Groups (the `groups` claim) whose members may use the console, separated by commas or spaces |
| `RWORKER_WEB_OIDC_SCOPES` | Scopes to request, separated by spaces. Default `openid profile groups_name` |
| `RWORKER_WEB_OIDC_SESSION_SECONDS` | How long a sign-in lasts, 60 to 2592000. Default 43200 (12 hours) |
| `RWORKER_WEB_OIDC_SESSION_KEY_FILE` | File with the key (at least 32 characters) that signs the cookies. Without it a key is generated into `$STATE_DIRECTORY/web-session.key` (mode 0600) on first use and kept, so sessions survive restarts |
| `RWORKER_WEB_ORIGIN` | The console's public origin, as for the other console modes. Required |

At least one of the allowed users and groups is required: without either,
nobody may sign in (and the console says so in its log). A user is allowed if
they are listed or in a listed group. A name matches with or without its
domain: `alice` and `alice@id.example.com` are the same person, as are
`admins` and `admins@id.example.com`, so it does not matter whether the
provider sends short or qualified names (Kanidm's `groups_name` scope gives
short ones). Changing the lists, or the client ID, ends all sessions.

The routes of the sign-in, all on the console origin:

| Path | |
| --- | --- |
| `/auth/login` | Starts a login. `?return=/path` is where to land afterwards; only paths of this console are accepted, anything else becomes `/` |
| `/auth/callback` | The provider's redirect target. Verifies the login, checks who may sign in and sets the session cookie |
| `/auth/logout` | Clears the session cookie and goes to the provider's `end_session_endpoint`, if it has one, else to `/auth/signed-out`. The console's *Sign out* link points here |
| `/auth/signed-out` | A page saying you are signed out |

The session is a signed cookie (`__Host-rworker_session`: `Secure`, `HttpOnly`,
`SameSite=Lax`, no `Domain`) with an expiry. The half-finished login travels in
a second signed cookie that lives ten minutes, so nothing is kept on the
controller. Opening `/` or `/terminal` without a session redirects to the
sign-in; the `/v1/ui/` calls and WebSockets answer 401, and the console then
navigates to `/auth/login` by itself. A request that carries the cookie and an
`Origin` header of another site is refused.

Everything else keeps working: with sign-in on, the trusted proxy header
(`web.proxyUser`) and the operator token still authorize requests, and the
`/v1/automation/` endpoints are unchanged and use their own bearer token.
Without `RWORKER_WEB_OIDC_ISSUER_URL` nothing changes at all. The controller
needs `curl` on its `PATH` for the calls to the provider, and reaches the
provider on every login and refreshes the keys at least every ten minutes.

With the NixOS module:

```nix
services.rworker.web = {
  enable = true;
  origin = "https://control.example.com";
  tokenFile = "/run/secrets/rworker-web-token";
  oidc = {
    enable = true;
    issuerUrl = "https://id.example.com/oauth2/openid/rworker";
    clientId = "rworker";
    clientSecretFile = "/run/secrets/rworker-oidc-client-secret";
    allowedGroups = [ "rworker-operators" ];
    # allowedUsers = [ "alice" ];
  };
};
```

| Option | Default | Environment variable |
| --- | --- | --- |
| `web.oidc.enable` | `false` | (the module sets the variables below only when on) |
| `web.oidc.issuerUrl` | none | `RWORKER_WEB_OIDC_ISSUER_URL` |
| `web.oidc.clientId` | none | `RWORKER_WEB_OIDC_CLIENT_ID` |
| `web.oidc.clientSecretFile` | none | `RWORKER_WEB_OIDC_CLIENT_SECRET_FILE` |
| `web.oidc.allowedUsers` | `[ ]` | `RWORKER_WEB_OIDC_ALLOWED_USERS` |
| `web.oidc.allowedGroups` | `[ ]` | `RWORKER_WEB_OIDC_ALLOWED_GROUPS` |
| `web.oidc.scopes` | `openid profile groups_name` | `RWORKER_WEB_OIDC_SCOPES` |
| `web.oidc.sessionSeconds` | `43200` | `RWORKER_WEB_OIDC_SESSION_SECONDS` |
| `web.oidc.sessionKeyFile` | none | `RWORKER_WEB_OIDC_SESSION_KEY_FILE` |

The secret files are runtime paths (a module assertion refuses Nix store
paths) and reach the console service through systemd's `LoadCredential`, so
the service account does not need to read the originals. The module adds
`curl` to the service, gives it the state directory `/var/lib/rworker-web`
(mode 0700, for the generated session key) and requires an HTTPS `issuerUrl`
and at least one allowed user or group. With sign-in on, `web.proxyUser` and
`web.signOutUrl` can stay as they are: the console's sign-out link points to
`/auth/logout` for signed-in sessions.
