{
  config,
  lib,
  pkgs,
  utils,
  ...
}:
let
  cfg = config.services.rworker;
  looks = import ./agent-looks.nix { inherit lib pkgs; };
  inventoryDirectory = "/run/rworker-inventory";
  eventDirectory = "/var/lib/rworker-events";
  # Client commands the controller runs (web console, logs, events) and its
  # local client name the controller as their control host.
  controlHostEnvironment = lib.optionalAttrs (cfg.controlHost != null) {
    RWORKER_HOST = cfg.controlHost;
  };
  eventEnvironment = controlHostEnvironment // {
    RWORKER_EVENT_DIRECTORY = eventDirectory;
    RWORKER_EVENT_RETENTION_DAYS = toString cfg.logCache.retentionDays;
  };
  logReaderEnvironment =
    controlHostEnvironment
    // {
      RWORKER_CONTROL_SOCKET = socket;
    }
    // lib.optionalAttrs (cfg.logCache.workerUser != null) {
      RWORKER_USER = cfg.logCache.workerUser;
    }
    // lib.optionalAttrs (cfg.logCache.identityFile != null) {
      RWORKER_LOG_CACHE_IDENTITY = cfg.logCache.identityFile;
    };
  socket = "/run/rworker-control.sock";
  webOrigin =
    if cfg.web.origin != null then
      cfg.web.origin
    else if cfg.api.https != null then
      "https://${cfg.api.https.serverName}"
    else
      null;
  webOidc = cfg.web.enable && cfg.web.oidc.enable;
  apiCredentials = "/run/credentials/rworker-inventory-api.service";
  webWorkerAccess =
    cfg.web.enable
    && cfg.web.operator != null
    && cfg.web.identityFile != null
    && cfg.web.publicKeyFile != null;
  operatorKeyAccess = cfg.operatorKeys.owner != null && cfg.operatorKeys.publicKeys != [ ];
  operatorKeysFile = pkgs.writeText "rworker-operator-keys" (
    lib.concatMapStrings (key: "${key}\n") cfg.operatorKeys.publicKeys
  );
  apiSocket = "/run/rworker-inventory-api/http.sock";
  apiUser = if cfg.web.enable && cfg.web.operator != null then cfg.web.operator else cfg.user;
  apiGroup = if cfg.api.https == null then cfg.group else "rworker-inventory-api";
  runtimeTools = [
    pkgs.coreutils
    pkgs.curl
    pkgs.openssh
    pkgs.openssl
    pkgs.openstackclient
  ];
  # Sandbox shared by every unit. A unit lists what else it writes in
  # `readWritePaths`; the state, cache and runtime directories it declares
  # itself are writable anyway. ProtectHome=read-only keeps /home readable,
  # so the SSH identity files below it (`web.identityFile`,
  # `logCache.identityFile`) still open, while the operator's rworker state
  # (known hosts, snapshots, the log cache) is listed as writable per unit.
  #
  # Deliberately left out:
  # - MemoryDenyWriteExecute: the OpenStack client is Python with cffi, which
  #   maps writable and executable memory.
  # - PrivateNetwork and IPAddressDeny: the units talk to OpenStack, the
  #   forges, the workers and the overlays.
  # AF_NETLINK stays allowed: glibc's getaddrinfo uses it (AI_ADDRCONFIG),
  # and ssh, curl and Python resolve names.
  hardeningDefaults = {
    NoNewPrivileges = true;
    ProtectSystem = "strict";
    ProtectHome = "read-only";
    PrivateTmp = true;
    PrivateDevices = true;
    ProtectKernelTunables = true;
    ProtectKernelModules = true;
    ProtectKernelLogs = true;
    ProtectControlGroups = true;
    ProtectClock = true;
    ProtectHostname = true;
    RestrictNamespaces = true;
    LockPersonality = true;
    RestrictRealtime = true;
    RestrictSUIDSGID = true;
    RestrictAddressFamilies = [
      "AF_UNIX"
      "AF_INET"
      "AF_INET6"
      "AF_NETLINK"
    ];
    SystemCallFilter = [ "@system-service" ];
    SystemCallArchitectures = "native";
    CapabilityBoundingSet = "";
    UMask = "0027";
  };
  # The rworker state of an account (known hosts, snapshots, the log cache)
  # lives in `$XDG_STATE_HOME/rworker`, by default below the account's home.
  homeState = user: "${config.users.users.${user}.home or "/var/empty"}/.local/state";
  # A sandboxed unit can only write a directory that exists when it starts
  # (ReadWritePaths), so the accounts' state directories are created up front.
  # Existing ones keep their mode.
  stateUsers = lib.unique (
    [
      cfg.user
      apiUser
    ]
    ++ lib.optional (cfg.logCache.operator != null) cfg.logCache.operator
  );
  homeStateRules =
    user:
    let
      account = config.users.users.${user} or null;
      home = account.home or "/var/empty";
      group = if account != null && account.group != "" then account.group else "-";
    in
    lib.optionals
      (
        account != null
        && !(builtins.elem home [
          "/var/empty"
          "/nonexistent"
        ])
      )
      (
        map (directory: "d ${directory} - ${user} ${group} -") [
          "${home}/.local"
          "${home}/.local/state"
          "${home}/.local/state/rworker"
        ]
      );
  # `name` names the unit's cache directory: the OpenStack client keeps a
  # cache below `$XDG_CACHE_HOME`, which would otherwise be a read-only home.
  hardened =
    {
      name,
      readWritePaths ? [ ],
      cache ? true,
      home ? "read-only",
    }:
    lib.optionalAttrs cfg.hardening.enable (
      hardeningDefaults
      // {
        ProtectHome = home;
        # The dash skips a path that does not exist (yet).
        ReadWritePaths = map (path: "-${path}") (readWritePaths ++ cfg.hardening.readWritePaths);
      }
      // lib.optionalAttrs cache {
        CacheDirectory = name;
        CacheDirectoryMode = "0700";
      }
    );
  cacheEnvironment =
    name: lib.optionalAttrs cfg.hardening.enable { XDG_CACHE_HOME = "/var/cache/${name}"; };
  # Secrets must stay out of the world-readable Nix store.
  notInStore = path: !lib.hasPrefix builtins.storeDir path;
  command = args: utils.escapeSystemdExecArgs ([ (lib.getExe cfg.package) ] ++ args);
  builderSocket = "/run/rworker-builder.sock";
  builderAccount = "rworker-builder";
  builderState = "/var/lib/rworker-builder-gateway";
  builderGate = pkgs.writeShellApplication {
    name = "rworker-builder-gate";
    runtimeInputs = [
      pkgs.coreutils
      pkgs.socat
    ];
    # Nix sends "<remote-program> --stdio". A selector as the remote
    # program (profile:NAME, arch:ARCH, pool:NAME) picks the leased worker.
    text = ''
      command="''${SSH_ORIGINAL_COMMAND:-}"
      selector=
      case "$command" in
        "nix-daemon --stdio" | "nix daemon --stdio") ;;
        *" --stdio")
          selector="''${command% --stdio}"
          if ! [[ "$selector" =~ ^(profile|arch|pool):[A-Za-z0-9._-]{1,64}$ ]]; then
            echo "Unknown builder selector; use profile:NAME, arch:ARCH or pool:NAME." >&2
            exit 126
          fi
          ;;
        *)
          echo "This account serves the Nix daemon protocol." >&2
          exit 126
          ;;
      esac
      # The session has to end with socat. In a pipeline the shell would also
      # wait for cat, and so for a client that waits for us: a failed gateway
      # would hang the build instead of failing it.
      exec 3<&0
      exec socat -t60 STDIO UNIX-CONNECT:${builderSocket} < <(
        printf '%s%s\n' "''${SSH_CONNECTION%% *}" "''${selector:+ $selector}"
        exec cat <&3 2>/dev/null
      ) 3<&-
    '';
  };
  builderCommand =
    mode:
    command [
      "__builder-gateway"
      cfg.settingsFile
      builderState
      mode
      cfg.builderGateway.profile
      (toString cfg.builderGateway.leaseSeconds)
      (toString cfg.builderGateway.idleSeconds)
      (if cfg.builderGateway.clientNamesFile == null then "-" else cfg.builderGateway.clientNamesFile)
    ];
  builderLogLimits = "${toString cfg.logCache.retentionDays}:${toString cfg.logCache.maxMiB}:${toString cfg.logCache.maxJobMiB}";
  builderService =
    hardened {
      name = "rworker-builder";
      # Leasing or ending a hosted runner updates the GitHub lease state.
      readWritePaths = [
        inventoryDirectory
        eventDirectory
      ]
      ++ lib.optional cfg.githubActions.enable "/var/lib/rworker-github";
    }
    // {
      User = cfg.user;
      Group = cfg.group;
      StateDirectory = "rworker-builder-gateway";
      StateDirectoryMode = "0700";
      UMask = "0077";
    };
  client = pkgs.symlinkJoin {
    name = "rworker-local-client";
    paths = [ cfg.package ];
    nativeBuildInputs = [ pkgs.makeWrapper ];
    postBuild = ''
      wrapProgram "$out/bin/rworker" \
        --set RWORKER_CONTROL_SOCKET ${socket} \
        ${
          lib.optionalString (
            cfg.controlHost != null
          ) "--set-default RWORKER_HOST ${lib.escapeShellArg cfg.controlHost}"
        } \
        --set RWORKER_CONTROL_SSH_COMPAT 1 \
        ${lib.optionalString cfg.builderGateway.enable "--set RWORKER_BUILDER_ARCHIVE 1"} \
        ${lib.optionalString (cfg.logCache.operator != null) (
          "--set RWORKER_LOG_ARCHIVE_LIMITS "
          + lib.escapeShellArg "${toString cfg.logCache.retentionDays}:${toString cfg.logCache.maxMiB}:${toString cfg.logCache.maxJobMiB}"
        )}
    '';
  };
in
{
  options.services.rworker = {
    enable = lib.mkEnableOption "the rworker control socket and local client";
    operatorKeys = {
      owner = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "alice";
        description = "Operator whose devices' workers (owner `OPERATOR@DEVICE`, for example a phone's lease) also accept `publicKeys`.";
      };
      publicKeys = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "ssh-ed25519 AAAA... alice@workstation" ];
        description = "The operator's client SSH public keys, authorized (without agent, port or X11 forwarding) on every worker owned by one of the operator's devices, so `jobs`, `logs` and `ssh` work from any of the operator's workstations.";
      };
    };
    web = {
      enable = lib.mkEnableOption "the HTTPS rworker operator console";
      operator = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = cfg.logCache.operator;
        description = "Local account whose rworker permissions and SSH identity the web console uses.";
      };
      origin = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "https://console.example.com";
        description = "HTTPS origin of an independently configured authenticated reverse proxy. Defaults to the built-in HTTPS API hostname.";
      };
      proxyUser = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Single authenticated Remote-User accepted from a trusted reverse proxy that overwrites the header on every console route.";
      };
      agentLooks = looks.options;
      signOutUrl = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "HTTPS sign-out URL of a trusted reverse proxy's identity provider.";
      };
      identityFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Private SSH identity used by the console for worker connections.";
      };
      tokenFile = lib.mkOption {
        type = lib.types.str;
        example = "/run/secrets/rworker-web-token";
        description = "Runtime file containing a random token of at least 32 characters, readable by the console operator.";
      };
      publicKeyFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Console SSH public key. With identityFile set, provisioning also authorizes it on the console operator’s workers.";
      };
      oidc = {
        enable = lib.mkEnableOption "OpenID Connect sign-in of the console itself, without an authenticating reverse proxy. The operator token and `proxyUser` keep working";
        issuerUrl = lib.mkOption {
          type = lib.types.str;
          default = "";
          example = "https://id.example.com/oauth2/openid/rworker";
          description = "HTTPS issuer URL of the OpenID Connect provider. Its discovery document is read from `<issuerUrl>/.well-known/openid-configuration`. Register `<web origin>/auth/callback` as the redirect URL.";
        };
        clientId = lib.mkOption {
          type = lib.types.str;
          default = "";
          example = "rworker";
          description = "Client ID of the confidential client registered at the provider.";
        };
        clientSecretFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "/run/secrets/rworker-oidc-client-secret";
          description = "Runtime file holding the client secret (never a Nix store path). It is handed to the service with systemd's `LoadCredential`, so the service user does not need to read the original.";
        };
        allowedUsers = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          example = [ "alice" ];
          description = "Users, by the ID token's `preferred_username`, who may use the console. With or without the domain (`alice` or `alice@id.example.com`). At least one user or group is required.";
        };
        allowedGroups = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          example = [ "rworker-operators" ];
          description = "Groups, from the ID token's `groups` claim, whose members may use the console. With or without the domain.";
        };
        scopes = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [
            "openid"
            "profile"
            "groups_name"
          ];
          description = "Scopes to request. `groups_name` is Kanidm's scope for short group names in the `groups` claim; use the scope of your provider that adds groups.";
        };
        sessionSeconds = lib.mkOption {
          type = lib.types.ints.between 60 2592000;
          default = 43200;
          description = "How long a sign-in lasts.";
        };
        sessionKeyFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "Runtime file with the key (at least 32 characters) that signs the session cookies. Unset, the service generates one into its state directory (`/var/lib/rworker-web`) and keeps it, so sessions survive restarts.";
        };
      };
    };
    api.https = lib.mkOption {
      default = null;
      description = "Serve the read API through nginx with mandatory client certificates on a private address.";
      type = lib.types.nullOr (
        lib.types.submodule {
          options = {
            serverName = lib.mkOption { type = lib.types.str; };
            listenAddress = lib.mkOption { type = lib.types.str; };
            certificateFile = lib.mkOption { type = lib.types.str; };
            certificateKeyFile = lib.mkOption { type = lib.types.str; };
            clientCAFile = lib.mkOption { type = lib.types.str; };
          };
        }
      );
    };
    githubActions = {
      enable = lib.mkEnableOption "GitHub Actions workers and their SSH relay";
      serverName = lib.mkOption {
        type = lib.types.str;
        example = "rworker-agent.example.com";
        description = "Public HTTPS hostname for GitHub runner registration.";
      };
      authorizedKeysFile = lib.mkOption {
        type = lib.types.str;
        example = "/run/secrets/rworker-github-relay-keys";
        description = "Runtime authorized_keys file readable by the GitHub relay account.";
      };
      app = {
        idFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "/run/secrets/rworker-github-app-id";
          description = ''
            Runtime file with the numeric ID of a GitHub App installed on the
            workflow repository. With `privateKeyFile` and `repository`, the
            module mints and refreshes a repository-scoped installation token
            (`actions: write`, valid for one hour) at {option}`app.tokenFile`.
            Point `githubActions.tokenFile` of the runtime JSON there. Keys
            never enter the Nix store.
          '';
        };
        privateKeyFile = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "/run/secrets/rworker-github-app-key";
          description = "Runtime file with the PEM private key of the GitHub App.";
        };
        repository = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          example = "owner/project";
          description = "Workflow repository (OWNER/NAME), the same as `githubActions.repository` in the runtime JSON. The token is limited to it.";
        };
        refreshInterval = lib.mkOption {
          type = lib.types.str;
          default = "20m";
          description = "Time between token refreshes (systemd time span). Installation tokens expire after one hour.";
        };
        tokenFile = lib.mkOption {
          type = lib.types.str;
          default = "/run/rworker-github-token/token";
          readOnly = true;
          description = "Runtime file holding the current installation token, readable by the rworker group. Use it as `githubActions.tokenFile` in the runtime JSON; the controller reads it on every request.";
        };
      };
    };
    gitlabCi = {
      enable = lib.mkEnableOption "GitLab CI workers and their SSH relay";
      serverName = lib.mkOption {
        type = lib.types.str;
        example = "rworker-agent.example.com";
        description = "Public HTTPS hostname for GitLab runner registration.";
      };
      authorizedKeysFile = lib.mkOption {
        type = lib.types.str;
        example = "/run/secrets/rworker-gitlab-relay-keys";
        description = "Runtime authorized_keys file readable by the GitLab relay account.";
      };
    };
    builderGateway = {
      enable = lib.mkEnableOption "the on-demand SSH Nix builder gateway";
      authorizedKeysFile = lib.mkOption {
        type = lib.types.str;
        example = "/run/secrets/rworker-builder-authorized-keys";
        description = "Runtime authorized_keys file readable by the dedicated gateway SSH account.";
      };
      profile = lib.mkOption {
        type = lib.types.str;
        default = "standard";
        description = "Worker profile to provision for remote Nix builds.";
      };
      clientNamesFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "/run/secrets/rworker-builder-client-names.json";
        description = "Runtime JSON mapping SSH peer IP addresses to client machine names. Unmapped clients are identified by their IP.";
      };
      leaseSeconds = lib.mkOption {
        type = lib.types.ints.positive;
        default = 7200;
        description = "Maximum requested worker lifetime, subject to the normal controller limit.";
      };
      idleSeconds = lib.mkOption {
        type = lib.types.ints.positive;
        default = 300;
        description = "Keep the leased worker warm for this long after its last SSH session ends.";
      };
      maxConnections = lib.mkOption {
        type = lib.types.ints.positive;
        default = 8;
        description = "Maximum simultaneous gateway connections sharing the leased worker.";
      };
    };
    builderClient = {
      enable = lib.mkEnableOption "the on-demand rworker entry in /etc/nix/machines";
      hostName = lib.mkOption {
        type = lib.types.str;
        example = "builder.example.com";
        description = "SSH host name of the rworker builder gateway.";
      };
      identityFile = lib.mkOption {
        type = lib.types.str;
        example = "/run/secrets/rworker-builder-key";
        description = "Runtime SSH private key path readable by the local Nix daemon.";
      };
      publicHostKey = lib.mkOption {
        type = lib.types.str;
        description = "Base64-encoded SSH public host-key line of the stable gateway.";
      };
      systems = lib.mkOption {
        type = lib.types.nonEmptyListOf lib.types.str;
        default = [ pkgs.stdenv.hostPlatform.system ];
        description = "Systems the configured worker profile can build.";
      };
      maxJobs = lib.mkOption {
        type = lib.types.ints.positive;
        default = 1;
        description = "Maximum concurrent builds Nix schedules on this entry from this client.";
      };
      speedFactor = lib.mkOption {
        type = lib.types.ints.positive;
        default = 1;
        description = "Relative speed Nix uses when choosing among builders.";
      };
      supportedFeatures = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "Nix system features the worker image provides.";
      };
      mandatoryFeatures = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        description = "Features a derivation must request before Nix selects this builder.";
      };
      selector = lib.mkOption {
        type = lib.types.nullOr (lib.types.strMatching "(profile|arch|pool):[A-Za-z0-9._-]{1,64}");
        default = null;
        example = "profile:large-builder";
        description = "Worker the gateway leases for this entry: `profile:NAME`, `arch:ARCH` or `pool:NAME`. Null uses the gateway's default profile.";
      };
      extraMachines = lib.mkOption {
        type = lib.types.listOf (
          lib.types.submodule {
            options = {
              selector = lib.mkOption {
                type = lib.types.strMatching "(profile|arch|pool):[A-Za-z0-9._-]{1,64}";
                example = "arch:aarch64";
                description = "Worker the gateway leases for this entry.";
              };
              systems = lib.mkOption {
                type = lib.types.nonEmptyListOf lib.types.str;
                example = [ "aarch64-linux" ];
                description = "Systems the selected worker can build.";
              };
              maxJobs = lib.mkOption {
                type = lib.types.ints.positive;
                default = 1;
                description = "Maximum concurrent builds on this entry.";
              };
              speedFactor = lib.mkOption {
                type = lib.types.ints.positive;
                default = 1;
                description = "Relative speed Nix uses when choosing among builders.";
              };
              supportedFeatures = lib.mkOption {
                type = lib.types.listOf lib.types.str;
                default = [ ];
                description = "Nix system features the selected worker provides.";
              };
              mandatoryFeatures = lib.mkOption {
                type = lib.types.listOf lib.types.str;
                default = [ ];
                description = "Features a derivation must request before Nix selects this entry.";
              };
            };
          }
        );
        default = [ ];
        description = "Further gateway entries, each leasing its own worker, e.g. an aarch64 builder.";
      };
    };
    logCache = {
      operator = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Unix account that collects and reads cached job logs. It must already have pinned SSH access to its workers without an interactive agent.";
      };
      identityFile = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        description = "Dedicated worker SSH private key path on the control host.";
      };
      workerUser = lib.mkOption {
        type = lib.types.nullOr lib.types.str;
        default = null;
        example = "rworker";
        description = "Override the remote worker login for collection when jobs run under a separate account.";
      };
      retentionDays = lib.mkOption {
        type = lib.types.ints.positive;
        default = 7;
        description = "Maximum age from the source log's last modification.";
      };
      maxMiB = lib.mkOption {
        type = lib.types.ints.positive;
        default = 2048;
        description = "Maximum total retained log bytes, in MiB.";
      };
      maxJobMiB = lib.mkOption {
        type = lib.types.ints.between 1 256;
        default = 32;
        description = "Maximum retained tail per job, in MiB.";
      };
    };
    reaper.enable = lib.mkEnableOption "periodic reaping of expired ad-hoc workers";
    reaper.dryRun = lib.mkEnableOption "reporting reaper decisions without changing workers";
    autoscaler = {
      enable = lib.mkEnableOption "nixbot build-pool autoscaling";
      settingsFile = lib.mkOption {
        type = lib.types.str;
        description = "Runtime JSON settings path for the autoscaler.";
      };
      user = lib.mkOption {
        type = lib.types.str;
        default = "nixbot";
        description = "Existing account running the autoscaler.";
      };
      group = lib.mkOption {
        type = lib.types.str;
        default = "nixbot";
        description = "Existing group running the autoscaler.";
      };
      unitName = lib.mkOption {
        type = lib.types.str;
        default = "nixbot-autoscaler";
        example = "circus-autoscaler";
        description = ''
          Systemd unit of the autoscaler, so a host can run a pool other than
          nixbot's (for example one scaled on Circus demand) under its own name.
        '';
      };
      description = lib.mkOption {
        type = lib.types.str;
        default = "Autoscale the nixbot worker pool";
        description = "Description of the autoscaler unit.";
      };
      webConsoleAccess = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = "Authorize the web console SSH key on new pool workers.";
      };
    };
    autoscalers = lib.mkOption {
      type = lib.types.attrsOf (
        lib.types.submodule (
          { name, ... }:
          {
            options = {
              settingsFile = lib.mkOption {
                type = lib.types.str;
                description = "Runtime JSON settings path for this autoscaler.";
              };
              user = lib.mkOption {
                type = lib.types.str;
                default = "rworker";
                description = "Existing account running this autoscaler.";
              };
              group = lib.mkOption {
                type = lib.types.str;
                default = "rworker";
                description = "Existing group running this autoscaler.";
              };
              description = lib.mkOption {
                type = lib.types.str;
                default = "Autoscale the ${name} worker pool";
                description = "Systemd unit description.";
              };
              webConsoleAccess = lib.mkOption {
                type = lib.types.bool;
                default = true;
                description = ''
                  Authorize the web console's SSH key, restricted to sessions
                  without forwarding, on this pool's new workers, so the
                  console lists their jobs and opens terminals on them. Takes
                  effect when `web.operator`, `web.identityFile` and
                  `web.publicKeyFile` are set.
                '';
              };
            };
          }
        )
      );
      default = { };
      description = ''
        Additional named autoscaler services. Attribute names are systemd
        unit names; the legacy `autoscaler` option remains available for a
        single existing pool.
      '';
    };
    hardening = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Sandbox every unit of the module (read-only system and home,
          private /tmp and /dev, no capabilities, restricted system calls and
          address families). Disable it to rule the sandbox out when a unit
          fails to write a path.
        '';
      };
      readWritePaths = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "/var/lib/rworker" ];
        description = ''
          Further paths every unit may write. List the `stateDir` of the
          settings files (the known-hosts files and the creation lock) and of
          every autoscaler's settings, and any other path they name that the
          services write to. The module already covers the inventory, event,
          lease, builder and log directories and the operator's rworker state
          below its home.
        '';
      };
    };
    package = lib.mkOption {
      type = lib.types.package;
      description = "The rworker package providing both client and server.";
    };
    controlHost = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = config.networking.hostName;
      defaultText = lib.literalExpression "config.networking.hostName";
      example = "control.example.com";
      description = ''
        SSH name of this controller as clients reach it (`RWORKER_HOST` for
        the client commands it runs). It appears in Nix builder lines the
        web console hands out for GitHub-hosted workers.
      '';
    };
    settingsFile = lib.mkOption {
      type = lib.types.str;
      example = "/run/secrets/rworker-settings.json";
      description = "Runtime JSON settings path. The service user must be able to read it and the referenced credential files.";
    };
    user = lib.mkOption {
      type = lib.types.str;
      default = "rworker";
      description = "Existing account under which control requests run.";
    };
    group = lib.mkOption {
      type = lib.types.str;
      default = "rworker";
      description = "Existing group whose members can submit control requests.";
    };
  };

  config = lib.mkMerge [
    {
      assertions = [
        {
          assertion = !cfg.autoscaler.enable || !(builtins.hasAttr cfg.autoscaler.unitName cfg.autoscalers);
          message = "The legacy rworker autoscaler unitName must not collide with a named autoscaler.";
        }
        {
          assertion =
            !(cfg.githubActions.enable && cfg.gitlabCi.enable)
            || cfg.githubActions.serverName != cfg.gitlabCi.serverName;
          message = "services.rworker.githubActions.serverName and gitlabCi.serverName must differ: both would define the same nginx virtual host.";
        }
      ];
    }
    (lib.mkIf cfg.enable {
      assertions =
        let
          accounts = [
            {
              option = "user";
              name = cfg.user;
              exists = config.users.users ? ${cfg.user};
            }
            {
              option = "group";
              name = cfg.group;
              exists = config.users.groups ? ${cfg.group};
            }
          ]
          ++ lib.optionals cfg.autoscaler.enable [
            {
              option = "autoscaler.user";
              name = cfg.autoscaler.user;
              exists = config.users.users ? ${cfg.autoscaler.user};
            }
            {
              option = "autoscaler.group";
              name = cfg.autoscaler.group;
              exists = config.users.groups ? ${cfg.autoscaler.group};
            }
          ]
          ++ lib.concatLists (
            lib.mapAttrsToList (unit: autoscaler: [
              {
                option = "autoscalers.${unit}.user";
                name = autoscaler.user;
                exists = config.users.users ? ${autoscaler.user};
              }
              {
                option = "autoscalers.${unit}.group";
                name = autoscaler.group;
                exists = config.users.groups ? ${autoscaler.group};
              }
            ]) cfg.autoscalers
          );
        in
        map (account: {
          assertion = account.exists;
          message = "services.rworker.${account.option} `${account.name}` must exist: the module does not create it. Define it in users.users or users.groups.";
        }) accounts;
    })
    (lib.mkIf cfg.enable {
      assertions =
        let
          # Settings files may be generated into the store: they name the
          # credential files rather than holding the credentials.
          secretPaths = {
            "web.tokenFile" = lib.optionalString cfg.web.enable cfg.web.tokenFile;
            "web.identityFile" = lib.optionalString (cfg.web.identityFile != null) cfg.web.identityFile;
            "web.oidc.clientSecretFile" = lib.optionalString (
              cfg.web.enable && cfg.web.oidc.enable && cfg.web.oidc.clientSecretFile != null
            ) cfg.web.oidc.clientSecretFile;
            "web.oidc.sessionKeyFile" = lib.optionalString (
              cfg.web.enable && cfg.web.oidc.enable && cfg.web.oidc.sessionKeyFile != null
            ) cfg.web.oidc.sessionKeyFile;
            "logCache.identityFile" = lib.optionalString (
              cfg.logCache.identityFile != null
            ) cfg.logCache.identityFile;
            "api.https.certificateKeyFile" = lib.optionalString (
              cfg.api.https != null
            ) cfg.api.https.certificateKeyFile;
            "builderClient.identityFile" =
              lib.optionalString cfg.builderClient.enable cfg.builderClient.identityFile;
          };
        in
        lib.mapAttrsToList (name: path: {
          assertion = notInStore path;
          message = "services.rworker.${name} must not be in the Nix store: it is world-readable. Use a runtime secret path.";
        }) secretPaths;
    })
    (lib.mkIf cfg.web.enable {
      assertions = [
        {
          assertion =
            cfg.enable && webOrigin != null && lib.hasPrefix "https://" webOrigin && cfg.web.operator != null;
          message = "The rworker web console requires the server, an HTTPS API and an operator account.";
        }
        {
          assertion = lib.hasPrefix "/" cfg.web.tokenFile;
          message = "The rworker web tokenFile must be an absolute runtime path.";
        }
        {
          assertion = cfg.web.proxyUser == null || cfg.web.origin != null;
          message = "Trusted proxy authentication requires an explicitly configured web.origin.";
        }
        {
          assertion =
            !cfg.web.oidc.enable
            || (
              lib.hasPrefix "https://" cfg.web.oidc.issuerUrl
              && cfg.web.oidc.clientId != ""
              && cfg.web.oidc.clientSecretFile != null
              && lib.hasPrefix "/" cfg.web.oidc.clientSecretFile
            );
          message = "services.rworker.web.oidc needs an https issuerUrl, a clientId and an absolute clientSecretFile.";
        }
        {
          assertion =
            !cfg.web.oidc.enable || cfg.web.oidc.allowedUsers != [ ] || cfg.web.oidc.allowedGroups != [ ];
          message = "services.rworker.web.oidc needs allowedUsers or allowedGroups: without either nobody may sign in.";
        }
      ];
    })
    (lib.mkIf cfg.enable {
      environment.systemPackages = [ client ];
      systemd.tmpfiles.rules = [
        "d ${eventDirectory} 2770 ${cfg.user} ${cfg.group} -"
      ]
      ++ lib.optionals cfg.hardening.enable (lib.concatMap homeStateRules stateUsers);
      systemd = {
        sockets.rworker-control = {
          wantedBy = [ "sockets.target" ];
          socketConfig = {
            Accept = true;
            ListenStream = socket;
            SocketMode = "0660";
            SocketUser = cfg.user;
            SocketGroup = cfg.group;
          };
        };
        services = {
          rworker-inventory = {
            description = "Refresh shared rworker inventory";
            wantedBy = [ "multi-user.target" ];
            wants = [ "network-online.target" ];
            after = [ "network-online.target" ];
            path = runtimeTools;
            environment =
              eventEnvironment
              // cacheEnvironment "rworker-inventory"
              // {
                RWORKER_INVENTORY_DIRECTORY = inventoryDirectory;
              };
            serviceConfig =
              hardened {
                name = "rworker-inventory";
                # The `ls` child runs without RWORKER_INVENTORY_DIRECTORY, so
                # it caches the forge lease rows in the forge state directory.
                readWritePaths = [
                  eventDirectory
                ]
                ++ lib.optional cfg.githubActions.enable "/var/lib/rworker-github"
                ++ lib.optional cfg.gitlabCi.enable "/var/lib/rworker-gitlab";
              }
              // {
                User = cfg.user;
                Group = cfg.group;
                RuntimeDirectory = "rworker-inventory";
                RuntimeDirectoryMode = "0750";
                UMask = "0027";
                Restart = "on-failure";
                RestartSec = "2s";
                ExecStart = command [
                  "server"
                  cfg.settingsFile
                  "refresh-inventory"
                ];
              };
          };
          rworker-inventory-api = {
            description = "rworker inventory HTTP API";
            wantedBy = [ "multi-user.target" ];
            wants = [ "rworker-inventory.service" ] ++ lib.optional cfg.web.enable "rworker-control.socket";
            after = [ "rworker-inventory.service" ] ++ lib.optional cfg.web.enable "rworker-control.socket";
            path =
              lib.optionals cfg.web.enable [
                pkgs.coreutils
                pkgs.openssh
              ]
              ++ lib.optional webOidc pkgs.curl;
            environment =
              controlHostEnvironment
              // cacheEnvironment "rworker-inventory-api"
              // {
                RWORKER_INVENTORY_DIRECTORY = inventoryDirectory;
              }
              // lib.optionalAttrs (cfg.web.enable && webOrigin != null) {
                RWORKER_WEB_ORIGIN = webOrigin;
                RWORKER_WEB_TOKEN_FILE = cfg.web.tokenFile;
                RWORKER_EVENT_DIRECTORY = eventDirectory;
                RWORKER_CONTROL_SOCKET = socket;
              }
              // lib.optionalAttrs cfg.web.enable (looks.environment cfg.web.agentLooks)
              // lib.optionalAttrs (cfg.web.enable && cfg.web.proxyUser != null) {
                RWORKER_WEB_PROXY_USER = cfg.web.proxyUser;
              }
              // lib.optionalAttrs (cfg.web.enable && cfg.web.signOutUrl != null) {
                RWORKER_WEB_SIGN_OUT_URL = cfg.web.signOutUrl;
              }
              // lib.optionalAttrs webOidc {
                RWORKER_WEB_OIDC_ISSUER_URL = cfg.web.oidc.issuerUrl;
                RWORKER_WEB_OIDC_CLIENT_ID = cfg.web.oidc.clientId;
                RWORKER_WEB_OIDC_CLIENT_SECRET_FILE = "${apiCredentials}/oidc-client-secret";
                RWORKER_WEB_OIDC_ALLOWED_USERS = lib.concatStringsSep " " cfg.web.oidc.allowedUsers;
                RWORKER_WEB_OIDC_ALLOWED_GROUPS = lib.concatStringsSep " " cfg.web.oidc.allowedGroups;
                RWORKER_WEB_OIDC_SCOPES = lib.concatStringsSep " " cfg.web.oidc.scopes;
                RWORKER_WEB_OIDC_SESSION_SECONDS = toString cfg.web.oidc.sessionSeconds;
              }
              // lib.optionalAttrs (webOidc && cfg.web.oidc.sessionKeyFile != null) {
                RWORKER_WEB_OIDC_SESSION_KEY_FILE = "${apiCredentials}/oidc-session-key";
              }
              //
                lib.optionalAttrs
                  (cfg.web.enable && cfg.web.operator == cfg.logCache.operator && cfg.logCache.workerUser != null)
                  {
                    RWORKER_USER = cfg.logCache.workerUser;
                  }
              // lib.optionalAttrs (cfg.web.enable && cfg.web.identityFile != null) {
                RWORKER_IDENTITY_FILE = cfg.web.identityFile;
              }
              // lib.optionalAttrs (cfg.web.enable && cfg.web.publicKeyFile != null) {
                RWORKER_KEY = cfg.web.publicKeyFile;
              }
              // lib.optionalAttrs (cfg.web.enable && cfg.builderGateway.enable) {
                RWORKER_BUILDER_ARCHIVE = "1";
              };
            serviceConfig =
              hardened {
                name = "rworker-inventory-api";
                readWritePaths = [
                  eventDirectory
                  (homeState apiUser)
                ];
              }
              // {
                User = apiUser;
                SupplementaryGroups = lib.optional cfg.web.enable cfg.group;
                Group = apiGroup;
                RuntimeDirectory = "rworker-inventory-api";
                RuntimeDirectoryMode = "0750";
                UMask = if cfg.web.enable then "0077" else "0007";
              }
              // lib.optionalAttrs webOidc {
                # The client secret (and the session key, if given) arrive as
                # credentials; the generated session key is kept in the state
                # directory.
                LoadCredential = [
                  "oidc-client-secret:${cfg.web.oidc.clientSecretFile}"
                ]
                ++ lib.optional (
                  cfg.web.oidc.sessionKeyFile != null
                ) "oidc-session-key:${cfg.web.oidc.sessionKeyFile}";
                StateDirectory = "rworker-web";
                StateDirectoryMode = "0700";
              }
              // {
                Restart = "on-failure";
                RestartSec = "5s";
                ExecStart = command [
                  "server"
                  cfg.settingsFile
                  "inventory-api"
                  apiSocket
                ];
              };
          };
          "rworker-control@" = {
            description = "rworker control request";
            wants = [ "rworker-inventory.service" ];
            after = [ "rworker-inventory.service" ];
            environment =
              eventEnvironment
              // cacheEnvironment "rworker-control"
              // {
                RWORKER_INVENTORY_DIRECTORY = inventoryDirectory;
              }
              // lib.optionalAttrs webWorkerAccess {
                RWORKER_WEB_WORKER_OWNER = cfg.web.operator;
              }
              // lib.optionalAttrs operatorKeyAccess {
                RWORKER_OPERATOR_KEYS_OWNER = cfg.operatorKeys.owner;
                RWORKER_OPERATOR_KEYS_FILE = "${operatorKeysFile}";
              }
              // lib.optionalAttrs cfg.builderGateway.enable {
                RWORKER_BUILDER_ARCHIVE_DIRECTORY = builderState;
              };
            path = runtimeTools;
            serviceConfig =
              hardened {
                name = "rworker-control";
                readWritePaths = [
                  inventoryDirectory
                  eventDirectory
                  (homeState cfg.user)
                ]
                ++ lib.optional cfg.githubActions.enable "/var/lib/rworker-github"
                ++ lib.optional cfg.gitlabCi.enable "/var/lib/rworker-gitlab"
                ++ lib.optional cfg.builderGateway.enable builderState;
              }
              // {
                User = cfg.user;
                Group = cfg.group;
                LoadCredential = lib.optional webWorkerAccess "rworker-web-worker-public-key:${cfg.web.publicKeyFile}";
                ExecStart = command [
                  "__serve-control-socket"
                  cfg.settingsFile
                ];
                StandardInput = "socket";
                StandardOutput = "socket";
                StandardError = "journal";
              };
          };
        };
      };
    })
    (lib.mkMerge (
      lib.mapAttrsToList
        (
          provider: options:
          let
            account = "rworker-${provider}-relay";
            apiGroup = "rworker-${provider}-api";
            apiSocket = "/run/${apiGroup}/http.sock";
          in
          lib.mkIf options.enable {
            assertions = [
              {
                assertion = cfg.enable;
                message = "The rworker ${provider} integration requires services.rworker.enable.";
              }
              {
                assertion =
                  lib.hasPrefix "/" options.authorizedKeysFile
                  && builtins.match "[^[:space:]]+" options.authorizedKeysFile != null;
                message = "The rworker ${provider} relay authorizedKeysFile must be an absolute runtime path without whitespace.";
              }
            ];
            users = {
              groups = {
                ${account} = { };
                ${apiGroup} = { };
              };
              users = {
                ${account} = {
                  isSystemUser = true;
                  group = account;
                  shell = pkgs.bash;
                };
                ${config.services.nginx.user}.extraGroups = [ apiGroup ];
              };
            };
            services.openssh = {
              enable = true;
              extraConfig = ''
                Match User ${account}
                  AuthorizedKeysFile ${options.authorizedKeysFile}
                  AuthenticationMethods publickey
                  MaxSessions 0
                  AllowTcpForwarding remote
                  AllowStreamLocalForwarding no
                  GatewayPorts no
                  PermitListen 127.0.0.1:*
                  PermitTunnel no
                  PermitTTY no
                  PermitUserRC no
                Match All
              '';
            };
            services.nginx = {
              enable = true;
              # The runner endpoint is public. A runner polls every few
              # seconds, so this only stops floods from one address.
              appendHttpConfig = ''
                limit_req_zone $binary_remote_addr zone=rworker_${provider}_agent:1m rate=10r/s;
              '';
              virtualHosts.${options.serverName} = {
                forceSSL = true;
                enableACME = true;
                locations = {
                  "/".return = "404";
                  "/v1/agent/jobs/" = {
                    proxyPass = "http://unix:${apiSocket}:";
                    extraConfig = ''
                      client_max_body_size 4k;
                      limit_req zone=rworker_${provider}_agent burst=20 nodelay;
                      limit_req_status 429;
                    '';
                  };
                };
              };
            };
            systemd.services = {
              ${apiGroup} = {
                description = "rworker ${provider} runner API";
                wantedBy = [ "multi-user.target" ];
                environment = cacheEnvironment "rworker-${provider}-api";
                serviceConfig =
                  hardened {
                    name = "rworker-${provider}-api";
                    readWritePaths = [
                      inventoryDirectory
                      eventDirectory
                      (homeState cfg.user)
                    ];
                  }
                  // {
                    User = cfg.user;
                    Group = apiGroup;
                    SupplementaryGroups = [ cfg.group ];
                    RuntimeDirectory = apiGroup;
                    RuntimeDirectoryMode = "0750";
                    StateDirectory = "rworker-${provider}";
                    StateDirectoryMode = "0700";
                    UMask = "0077";
                    Restart = "on-failure";
                    RestartSec = "5s";
                    ExecStartPre = "${pkgs.coreutils}/bin/rm -f ${apiSocket}";
                    ExecStart = command [
                      "server"
                      cfg.settingsFile
                      "github-agent-api"
                      apiSocket
                    ];
                  };
              };
              "rworker-${provider}-reap" = {
                description = "Reconcile ${provider} worker leases";
                after = [ "${apiGroup}.service" ];
                # A failed run leaves the unit "failed", which the timer's
                # OnUnitInactiveSec never fires on again: retry instead (for
                # example while the forge token is not there yet after a boot).
                unitConfig.StartLimitIntervalSec = 0;
                environment = cacheEnvironment "rworker-${provider}-reap";
                serviceConfig =
                  hardened {
                    name = "rworker-${provider}-reap";
                    readWritePaths = [
                      "/var/lib/rworker-${provider}"
                      inventoryDirectory
                      eventDirectory
                      (homeState cfg.user)
                    ];
                  }
                  // {
                    Type = "oneshot";
                    User = cfg.user;
                    Group = cfg.group;
                    Restart = "on-failure";
                    RestartSec = "1m";
                    ExecStart = command [
                      "server"
                      cfg.settingsFile
                      "${provider}-reap"
                    ];
                  };
              };
            };
            systemd.timers."rworker-${provider}-reap" = {
              wantedBy = [ "timers.target" ];
              timerConfig = {
                OnBootSec = "1m";
                OnUnitInactiveSec = "1m";
              };
            };
          }
        )
        {
          github = cfg.githubActions;
          gitlab = cfg.gitlabCi;
        }
    ))
    (lib.mkIf (cfg.githubActions.enable && cfg.githubActions.app.idFile != null) (
      let
        app = cfg.githubActions.app;
        tokenDirectory = dirOf app.tokenFile;
        absolute = path: path != null && lib.hasPrefix "/" path && !lib.hasPrefix builtins.storeDir path;
        refreshScript = pkgs.writeShellScript "rworker-github-token" ''
          set -euo pipefail
          pending="$(mktemp "${tokenDirectory}/.token.XXXXXXXX")"
          trap 'rm -f -- "$pending"' EXIT
          ${lib.getExe pkgs.python3} ${../scripts/github-app-token.py} \
            "$CREDENTIALS_DIRECTORY/app-id" "$CREDENTIALS_DIRECTORY/private-key" \
            ${lib.escapeShellArg app.repository} > "$pending"
          read -r token < "$pending"
          [[ "$token" =~ ^ghs_[[:graph:]]+$ ]]
          chmod 0440 "$pending"
          mv -f -- "$pending" ${lib.escapeShellArg app.tokenFile}
        '';
      in
      {
        assertions = [
          {
            assertion = absolute app.idFile && absolute app.privateKeyFile;
            message = "services.rworker.githubActions.app needs idFile and privateKeyFile as absolute runtime paths outside the Nix store.";
          }
          {
            assertion =
              app.repository != null && builtins.match "[^/[:space:]]+/[^/[:space:]]+" app.repository != null;
            message = "services.rworker.githubActions.app.repository must be set as OWNER/NAME.";
          }
        ];
        systemd = {
          services = {
            rworker-github-token = {
              description = "Refresh the repository-scoped rworker GitHub token";
              after = [ "network-online.target" ];
              wants = [ "network-online.target" ];
              path = [
                pkgs.coreutils
                pkgs.openssl
              ];
              serviceConfig = hardeningDefaults // {
                Type = "oneshot";
                # The App private key arrives through LoadCredential, which
                # needs no root: run as the service account, sandboxed.
                User = cfg.user;
                Group = cfg.group;
                # Needs neither the homes nor a cache.
                ProtectHome = true;
                ExecStart = refreshScript;
                LoadCredential = [
                  "app-id:${app.idFile}"
                  "private-key:${app.privateKeyFile}"
                ];
                RuntimeDirectory = baseNameOf tokenDirectory;
                RuntimeDirectoryMode = "0750";
                RuntimeDirectoryPreserve = "yes";
                TimeoutStartSec = "1min";
                UMask = "0077";
                # A failed run leaves the unit "failed", which OnUnitInactiveSec
                # never fires on again: retry until GitHub answers.
                Restart = "on-failure";
                RestartSec = "30s";
              };
              unitConfig.StartLimitIntervalSec = 0;
            };
            # Start the first mint together with the API, without waiting for
            # it: the controller reads the file per request and a request
            # before the first token fails and is retried by the caller.
            rworker-github-api.wants = [ "rworker-github-token.service" ];
            rworker-github-reap.wants = [ "rworker-github-token.service" ];
          };
          timers.rworker-github-token = {
            wantedBy = [ "timers.target" ];
            timerConfig = {
              OnBootSec = "30s";
              OnUnitInactiveSec = app.refreshInterval;
            };
          };
        };
      }
    ))
    (lib.mkIf cfg.builderGateway.enable {
      assertions = [
        {
          assertion = cfg.enable;
          message = "services.rworker.builderGateway requires services.rworker.enable.";
        }
        {
          assertion =
            lib.hasPrefix "/" cfg.builderGateway.authorizedKeysFile
            && builtins.match "[^[:space:]]+" cfg.builderGateway.authorizedKeysFile != null;
          message = "The rworker builder gateway authorizedKeysFile must be an absolute runtime path without whitespace.";
        }
        {
          # sshd's StrictModes refuses key files below the group-writable store.
          assertion = !lib.hasPrefix builtins.storeDir cfg.builderGateway.authorizedKeysFile;
          message = "The rworker builder gateway authorizedKeysFile must not be in the Nix store: sshd's StrictModes refuses it. Use a copied /etc file (environment.etc with mode) or a secret.";
        }
      ];
      users.groups.${builderAccount} = { };
      users.users.${builderAccount} = {
        isSystemUser = true;
        group = builderAccount;
        shell = pkgs.bash;
      };
      services.openssh = {
        enable = true;
        extraConfig = ''
          Match User ${builderAccount}
            AuthorizedKeysFile ${cfg.builderGateway.authorizedKeysFile}
            ForceCommand ${lib.getExe builderGate}
            AuthenticationMethods publickey
            DisableForwarding yes
            PermitTTY no
            PermitUserRC no
          Match All
        '';
      };
      systemd = {
        sockets.rworker-builder = {
          wantedBy = [ "sockets.target" ];
          socketConfig = {
            Accept = true;
            ListenStream = builderSocket;
            SocketMode = "0660";
            SocketUser = cfg.user;
            SocketGroup = builderAccount;
            MaxConnections = cfg.builderGateway.maxConnections;
          };
        };
        services = {
          "rworker-builder@" = {
            description = "On-demand rworker Nix daemon connection";
            environment = cacheEnvironment "rworker-builder" // {
              RWORKER_BUILDER_LOG_LIMITS = builderLogLimits;
              RWORKER_INVENTORY_DIRECTORY = inventoryDirectory;
              RWORKER_EVENT_DIRECTORY = eventDirectory;
            };
            path = runtimeTools;
            serviceConfig = builderService // {
              ExecStart = builderCommand "stdio";
              StandardInput = "socket";
              StandardOutput = "socket";
              StandardError = "journal";
            };
          };
          rworker-builder-reap = {
            description = "Delete the idle rworker builder lease";
            environment = cacheEnvironment "rworker-builder" // {
              RWORKER_BUILDER_LOG_LIMITS = builderLogLimits;
              RWORKER_INVENTORY_DIRECTORY = inventoryDirectory;
              # Deletions note their reason for the worker-deleted event.
              RWORKER_EVENT_DIRECTORY = eventDirectory;
            };
            path = runtimeTools;
            serviceConfig = builderService // {
              Type = "oneshot";
              ExecStart = builderCommand "reap";
            };
          };
        };
        timers.rworker-builder-reap = {
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnBootSec = "1m";
            OnUnitInactiveSec = "1m";
            AccuracySec = "5s";
          };
        };
      };
    })
    (lib.mkIf cfg.builderClient.enable {
      assertions = [
        {
          assertion =
            lib.hasPrefix "/" cfg.builderClient.identityFile
            && builtins.match "[^[:space:]]+" cfg.builderClient.identityFile != null
            && builtins.match "[A-Za-z0-9+/=]+" cfg.builderClient.publicHostKey != null;
          message = "The rworker builder client needs an absolute runtime identity path and a pinned base64 SSH host key.";
        }
      ];
      nix = {
        distributedBuilds = true;
        buildMachines =
          let
            # Nix appends the URI query to the store URL, and sends the
            # remote program as the SSH command.
            entry = selector: machine: {
              protocol = "ssh-ng";
              sshUser = builderAccount;
              sshKey = cfg.builderClient.identityFile;
              hostName =
                cfg.builderClient.hostName + lib.optionalString (selector != null) "?remote-program=${selector}";
              inherit (cfg.builderClient) publicHostKey;
              inherit (machine)
                systems
                maxJobs
                speedFactor
                supportedFeatures
                mandatoryFeatures
                ;
            };
          in
          [ (entry cfg.builderClient.selector cfg.builderClient) ]
          ++ map (machine: entry machine.selector machine) cfg.builderClient.extraMachines;
      };
    })
    (lib.mkIf (cfg.enable && cfg.api.https != null) {
      users.groups.rworker-inventory-api = { };
      users.users.${config.services.nginx.user}.extraGroups = [ apiGroup ];
      services.nginx = {
        enable = true;
        virtualHosts.${cfg.api.https.serverName} = {
          onlySSL = true;
          listen = [
            {
              addr = cfg.api.https.listenAddress;
              port = 443;
              ssl = true;
            }
          ];
          sslCertificate = cfg.api.https.certificateFile;
          sslCertificateKey = cfg.api.https.certificateKeyFile;
          extraConfig = ''
            ssl_client_certificate ${cfg.api.https.clientCAFile};
            ssl_verify_client on;
          '';
          locations = {
            "/v1/workers".proxyPass = "http://unix:${apiSocket}:";
            "= /v1/workers/events/ws" = {
              proxyPass = "http://unix:${apiSocket}:";
              proxyWebsockets = true;
            };
          }
          // lib.optionalAttrs (cfg.web.enable && cfg.web.origin == null) {
            "/".proxyPass = "http://unix:${apiSocket}:";
            "= /v1/ui/updates" = {
              proxyPass = "http://unix:${apiSocket}:";
              proxyWebsockets = true;
            };
            "/v1/ui/follow/" = {
              proxyPass = "http://unix:${apiSocket}:";
              proxyWebsockets = true;
            };
            "/v1/ui/action" = {
              proxyPass = "http://unix:${apiSocket}:";
              extraConfig = "proxy_read_timeout 920s;";
            };
            "= /v1/automation/workers" = {
              proxyPass = "http://unix:${apiSocket}:";
              proxyWebsockets = true;
            };
            "= /v1/automation/action" = {
              proxyPass = "http://unix:${apiSocket}:";
              extraConfig = "proxy_read_timeout 3620s;";
            };
          };
        };
      };
    })
    (lib.mkIf (cfg.enable && cfg.logCache.operator != null) {
      assertions = [
        {
          assertion = cfg.logCache.maxJobMiB <= cfg.logCache.maxMiB;
          message = "services.rworker.logCache.maxJobMiB must not exceed maxMiB";
        }
      ];
      systemd = {
        services.rworker-log-cache = {
          description = "Collect the operator's registered rworker job logs";
          path = [
            pkgs.coreutils
            pkgs.openssh
          ];
          environment = logReaderEnvironment;
          serviceConfig =
            hardened {
              name = "rworker-log-cache";
              readWritePaths = [ (homeState cfg.logCache.operator) ];
              cache = false;
            }
            // {
              Type = "oneshot";
              User = cfg.logCache.operator;
              UMask = "0077";
              TimeoutStartSec = "5min";
              ExecStart = command [
                "__collect-logs"
                (toString cfg.logCache.retentionDays)
                (toString cfg.logCache.maxMiB)
                (toString cfg.logCache.maxJobMiB)
              ];
            };
        };
        services.rworker-job-events = {
          description = "Observe registered rworker job lifecycle events";
          wantedBy = [ "multi-user.target" ];
          wants = [
            "rworker-control.socket"
            "rworker-inventory.service"
          ];
          after = [
            "rworker-control.socket"
            "rworker-inventory.service"
          ];
          path = [ pkgs.openssh ];
          environment =
            eventEnvironment
            // logReaderEnvironment
            // {
              XDG_STATE_HOME = "/var/lib/rworker-job-events";
              RWORKER_LOCAL_RELAY = "1";
            }
            # The console key reaches pool workers and the operator's hosted leases.
            // lib.optionalAttrs webWorkerAccess {
              RWORKER_POOL_IDENTITY = cfg.web.identityFile;
              RWORKER_WEB_WORKER_OWNER = cfg.web.operator;
            };
          serviceConfig =
            hardened {
              name = "rworker-job-events";
              readWritePaths = [ eventDirectory ];
              cache = false;
            }
            // {
              User = cfg.logCache.operator;
              SupplementaryGroups = [ cfg.group ];
              StateDirectory = "rworker-job-events";
              StateDirectoryMode = "0700";
              UMask = "0077";
              Restart = "on-failure";
              RestartSec = "5s";
              ExecStart = command [ "__collect-job-events" ];
            };
        };
        timers.rworker-log-cache = {
          wantedBy = [ "timers.target" ];
          timerConfig = {
            OnBootSec = "30s";
            OnUnitInactiveSec = "30s";
            AccuracySec = "5s";
          };
        };
      };
    })
    (lib.mkIf cfg.reaper.enable {
      systemd.services.rworker-reaper = {
        description = "Reap expired rworker instances";
        path = runtimeTools;
        # Deletions note their reason for the worker-deleted event.
        environment = eventEnvironment // cacheEnvironment "rworker-reaper";
        serviceConfig =
          hardened {
            name = "rworker-reaper";
            readWritePaths = [
              inventoryDirectory
              eventDirectory
              (homeState cfg.user)
            ];
          }
          // {
            Type = "oneshot";
            User = cfg.user;
            Group = cfg.group;
            ExecStart = command [
              "server"
              cfg.settingsFile
              "reap"
            ];
          };
      };
      systemd.timers.rworker-reaper = {
        wantedBy = [ "timers.target" ];
        timerConfig = {
          OnBootSec = "2m";
          OnUnitActiveSec = "1m";
        };
      };
    })
    (lib.mkIf cfg.autoscaler.enable {
      systemd.services.${cfg.autoscaler.unitName} = {
        inherit (cfg.autoscaler) description;
        wantedBy = [ "multi-user.target" ];
        after = [ "network-online.target" ];
        wants = [ "network-online.target" ];
        path = runtimeTools ++ [ pkgs.postgresql ];
        environment = cacheEnvironment cfg.autoscaler.unitName;
        serviceConfig =
          hardened {
            name = cfg.autoscaler.unitName;
            readWritePaths = [ (homeState cfg.autoscaler.user) ];
          }
          // {
            User = cfg.autoscaler.user;
            Group = cfg.autoscaler.group;
            LoadCredential = lib.optional (
              webWorkerAccess && cfg.autoscaler.webConsoleAccess
            ) "rworker-web-worker-public-key:${cfg.web.publicKeyFile}";
            ExecStart = command [
              "server"
              cfg.autoscaler.settingsFile
              "autoscale"
            ];
            Restart = "on-failure";
            RestartSec = "5s";
          };
      };
    })
    (lib.mkIf (cfg.autoscalers != { }) {
      systemd.services = lib.mapAttrs' (
        unitName: autoscaler:
        lib.nameValuePair unitName {
          inherit (autoscaler) description;
          wantedBy = [ "multi-user.target" ];
          after = [ "network-online.target" ];
          wants = [ "network-online.target" ];
          path = runtimeTools ++ [ pkgs.postgresql ];
          environment = cacheEnvironment unitName;
          serviceConfig =
            hardened {
              name = unitName;
              readWritePaths = [ (homeState autoscaler.user) ];
            }
            // {
              User = autoscaler.user;
              Group = autoscaler.group;
              LoadCredential = lib.optional (
                webWorkerAccess && autoscaler.webConsoleAccess
              ) "rworker-web-worker-public-key:${cfg.web.publicKeyFile}";
              ExecStart = command [
                "server"
                autoscaler.settingsFile
                "autoscale"
              ];
              Restart = "on-failure";
              RestartSec = "5s";
            };
        }
      ) cfg.autoscalers;
    })
  ];
}
