{
  nixpkgs,
  system,
  serverModule,
}:
let
  defaultApp = {
    idFile = "/run/secrets/github-app-id";
    privateKeyFile = "/run/secrets/github-app-key";
    repository = "owner/project";
  };
  evaluateWith =
    extra: app:
    nixpkgs.lib.nixosSystem {
      inherit system;
      modules = [
        serverModule
        {
          system.stateVersion = "25.11";
          users = {
            groups = {
              rworker = { };
              nixbot = { };
            };
            users = {
              rworker = {
                isSystemUser = true;
                group = "rworker";
              };
              nixbot = {
                isSystemUser = true;
                group = "nixbot";
              };
            };
          };
          security.acme.acceptTerms = true;
          security.acme.defaults.email = "admin@example.com";
          services.rworker = {
            enable = true;
            githubActions = {
              enable = true;
              serverName = "runner.example.com";
              authorizedKeysFile = "/run/secrets/github-relay-authorized-keys";
              inherit app;
            };
            gitlabCi = {
              enable = true;
              serverName = "gitlab-runner.example.com";
              authorizedKeysFile = "/run/secrets/gitlab-relay-authorized-keys";
            };
            builderGateway = {
              enable = true;
              authorizedKeysFile = "/run/secrets/builder-authorized-keys";
            };
            builderClient = {
              enable = true;
              hostName = "builder.example.com";
              identityFile = "/run/secrets/builder-key";
              publicHostKey = "dGVzdA==";
              systems = [ "x86_64-linux" ];
              mandatoryFeatures = [ "rworker" ];
              extraMachines = [
                {
                  selector = "arch:aarch64";
                  systems = [ "aarch64-linux" ];
                }
              ];
            };
            reaper.enable = true;
            logCache.operator = "operator";
            web = {
              enable = true;
              tokenFile = "/run/secrets/web-token";
              operator = "operator";
              identityFile = "/run/secrets/web-key";
              publicKeyFile = "/run/secrets/web-key.pub";
            };
            logCache.workerUser = "rworker";
            api.https = {
              serverName = "control.example.com";
              listenAddress = "127.0.0.1";
              certificateFile = "/run/secrets/server.pem";
              certificateKeyFile = "/run/secrets/server-key.pem";
              clientCAFile = "/run/secrets/client-ca.pem";
            };
            settingsFile = "/run/secrets/control.json";
            autoscaler = {
              enable = true;
              settingsFile = "/run/secrets/autoscaler.json";
            };
          };
        }
        extra
      ];
    };
  evaluate = evaluateWith { };
  evaluated = evaluate defaultApp;
  inherit (evaluated) config pkgs;
  failedAssertions =
    app:
    builtins.filter (nixpkgs.lib.hasInfix "githubActions.app") (
      map (a: a.message) (builtins.filter (a: !a.assertion) (evaluate app).config.assertions)
    );
  failures =
    extra:
    map (a: a.message) (
      builtins.filter (a: !a.assertion) (evaluateWith extra defaultApp).config.assertions
    );
  inherit (config.systemd) sockets services timers;
  # The console's own OpenID Connect sign-in.
  oidcWith = options: {
    services.rworker.web.oidc = {
      enable = true;
      issuerUrl = "https://id.example.com/oauth2/openid/rworker";
      clientId = "rworker";
      clientSecretFile = "/run/secrets/rworker-oidc-secret";
      allowedUsers = [ "alice" ];
      allowedGroups = [ "operators" ];
    }
    // options;
  };
  oidcApi = (evaluateWith (oidcWith { }) defaultApp).config.systemd.services.rworker-inventory-api;
in
assert sockets.rworker-control.socketConfig.ListenStream == "/run/rworker-control.sock";
assert sockets.rworker-control.socketConfig.Accept;
assert sockets.rworker-control.socketConfig.SocketMode == "0660";
assert services."rworker-control@".serviceConfig.StandardInput == "socket";
assert services.rworker-inventory-api.serviceConfig.Group == "rworker-inventory-api";
assert services.rworker-inventory-api.serviceConfig.User == "operator";
assert
  services.rworker-inventory-api.environment.RWORKER_WEB_ORIGIN == "https://control.example.com";
assert
  (builtins.head config.services.nginx.virtualHosts."control.example.com".listen).addr == "127.0.0.1";
# The looks of agents: nothing unless they are set, and one switch when off
assert !(services.rworker-inventory-api.environment ? RWORKER_AGENTS_FILE);
assert !(services.rworker-inventory-api.environment ? RWORKER_AGENT_LOOKS);
assert
  let
    console =
      agentLooks:
      (evaluateWith { services.rworker.web = { inherit agentLooks; }; } defaultApp)
      .config.systemd.services.rworker-inventory-api.environment;
    agents = [ { id = "claude-team"; } ];
    on = console { inherit agents; };
    off = console {
      inherit agents;
      enable = false;
    };
  in
  on ? RWORKER_AGENTS_FILE
  && !(on ? RWORKER_AGENT_LOOKS)
  && !(off ? RWORKER_AGENTS_FILE)
  && off.RWORKER_AGENT_LOOKS == "0";
assert timers.rworker-reaper.timerConfig.OnUnitActiveSec == "1m";
assert services.rworker-log-cache.serviceConfig.User == "operator";
assert
  services.nixbot-autoscaler.serviceConfig.LoadCredential == [
    "rworker-web-worker-public-key:/run/secrets/web-key.pub"
  ];
assert services.rworker-job-events.environment.RWORKER_LOCAL_RELAY == "1";
assert services.rworker-job-events.environment.RWORKER_WEB_WORKER_OWNER == "operator";
assert services.rworker-job-events.serviceConfig.User == "operator";
assert services.rworker-job-events.serviceConfig.SupplementaryGroups == [ "rworker" ];
assert services."rworker-control@".environment.RWORKER_EVENT_DIRECTORY == "/var/lib/rworker-events";
assert services.rworker-log-cache.environment.RWORKER_USER == "rworker";
assert timers.rworker-log-cache.timerConfig.OnUnitInactiveSec == "30s";
assert sockets.rworker-builder.socketConfig.Accept;
assert sockets.rworker-builder.socketConfig.SocketMode == "0660";
assert sockets.rworker-builder.socketConfig.SocketGroup == "rworker-builder";
assert sockets.rworker-builder.socketConfig.MaxConnections == 8;
assert services."rworker-builder@".serviceConfig.StandardOutput == "socket";
assert services."rworker-builder@".serviceConfig.StandardError == "journal";
assert pkgs.lib.hasSuffix ''"7200" "300" "-"'' services."rworker-builder@".serviceConfig.ExecStart;
assert timers.rworker-builder-reap.timerConfig.OnUnitInactiveSec == "1m";
assert services.rworker-github-api.serviceConfig.StateDirectory == "rworker-github";
assert timers.rworker-github-reap.timerConfig.OnUnitInactiveSec == "1m";
assert services.rworker-gitlab-api.serviceConfig.StateDirectory == "rworker-gitlab";
assert timers.rworker-gitlab-reap.timerConfig.OnUnitInactiveSec == "1m";
assert services.rworker-github-token.serviceConfig.Type == "oneshot";
assert services.rworker-github-token.serviceConfig.Restart == "on-failure";
assert services.rworker-github-token.serviceConfig.RestartSec == "30s";
assert services.rworker-github-token.serviceConfig.Group == "rworker";
assert services.rworker-github-token.serviceConfig.RuntimeDirectory == "rworker-github-token";
assert services.rworker-github-token.unitConfig.StartLimitIntervalSec == 0;
assert
  services.rworker-github-token.serviceConfig.LoadCredential == [
    "app-id:/run/secrets/github-app-id"
    "private-key:/run/secrets/github-app-key"
  ];
assert timers.rworker-github-token.timerConfig.OnBootSec == "30s";
assert timers.rworker-github-token.timerConfig.OnUnitInactiveSec == "20m";
assert config.services.rworker.githubActions.app.tokenFile == "/run/rworker-github-token/token";
assert services.rworker-github-api.wants == [ "rworker-github-token.service" ];
assert pkgs.lib.hasInfix "owner/project" (
  builtins.readFile services.rworker-github-token.serviceConfig.ExecStart
);
assert failedAssertions defaultApp == [ ];
assert builtins.length (failedAssertions (defaultApp // { idFile = "/nix/store/x-id"; })) == 1;
assert builtins.length (failedAssertions (defaultApp // { repository = null; })) == 1;
assert
  builtins.length (
    builtins.filter (nixpkgs.lib.hasInfix "must not be in the Nix store") (failures {
      services.rworker.web.tokenFile = nixpkgs.lib.mkForce "/nix/store/x-token";
    })
  ) == 1;
# Settings files only name the credential files: a generated store path is fine.
assert
  builtins.filter (nixpkgs.lib.hasInfix "must not be in the Nix store") (failures {
    services.rworker.settingsFile = nixpkgs.lib.mkForce "/nix/store/x-settings.json";
  }) == [ ];
assert
  builtins.length (
    builtins.filter (nixpkgs.lib.hasInfix "must exist") (failures {
      services.rworker.user = "ghost";
    })
  ) == 1;
# Every unit of the module is sandboxed, and the units that run the OpenStack
# client have a writable cache directory.
assert builtins.all
  (
    unit:
    let
      serviceConfig = services.${unit}.serviceConfig;
    in
    serviceConfig.NoNewPrivileges
    && serviceConfig.ProtectSystem == "strict"
    && serviceConfig.CapabilityBoundingSet == ""
    && serviceConfig.SystemCallFilter == [ "@system-service" ]
    && serviceConfig.PrivateTmp
    && !(serviceConfig ? MemoryDenyWriteExecute)
  )
  [
    "rworker-inventory"
    "rworker-inventory-api"
    "rworker-control@"
    "rworker-reaper"
    "rworker-log-cache"
    "rworker-job-events"
    "rworker-builder@"
    "rworker-builder-reap"
    "rworker-github-api"
    "rworker-github-reap"
    "rworker-gitlab-api"
    "rworker-gitlab-reap"
    "rworker-github-token"
    "nixbot-autoscaler"
  ];
assert services."rworker-control@".serviceConfig.CacheDirectory == "rworker-control";
assert services."rworker-control@".environment.XDG_CACHE_HOME == "/var/cache/rworker-control";
assert services.nixbot-autoscaler.environment.XDG_CACHE_HOME == "/var/cache/nixbot-autoscaler";
assert builtins.elem "-/run/rworker-inventory"
  services."rworker-control@".serviceConfig.ReadWritePaths;
assert builtins.elem "-/var/lib/rworker-events"
  services."rworker-job-events".serviceConfig.ReadWritePaths;
assert builtins.elem "-/var/lib/rworker-github"
  services.rworker-inventory.serviceConfig.ReadWritePaths;
assert builtins.elem "-/var/lib/rworker-gitlab"
  services.rworker-inventory.serviceConfig.ReadWritePaths;
assert builtins.all
  (unit: builtins.elem "-/var/lib/rworker-github" services.${unit}.serviceConfig.ReadWritePaths)
  [
    "rworker-builder@"
    "rworker-builder-reap"
  ];
assert services.rworker-inventory-api.serviceConfig.ProtectHome == "read-only";
assert pkgs.lib.hasInfix "zone=rworker_github_agent:1m" config.services.nginx.appendHttpConfig;
assert pkgs.lib.hasInfix "zone=rworker_gitlab_agent:1m" config.services.nginx.appendHttpConfig;
assert pkgs.lib.hasInfix "limit_req zone=rworker_github_agent"
  config.services.nginx.virtualHosts."runner.example.com".locations."/v1/agent/jobs/".extraConfig;
assert config.services.nginx.virtualHosts."runner.example.com".forceSSL;
assert pkgs.lib.hasInfix "PermitListen 127.0.0.1:*" config.services.openssh.extraConfig;
assert config.nix.distributedBuilds;
assert (builtins.head config.nix.buildMachines).protocol == "ssh-ng";
# Sign-in is off unless asked for: no variables, no credentials, no state.
assert !(services.rworker-inventory-api.environment ? RWORKER_WEB_OIDC_ISSUER_URL);
assert !(services.rworker-inventory-api.serviceConfig ? LoadCredential);
assert !(services.rworker-inventory-api.serviceConfig ? StateDirectory);
assert builtins.filter (nixpkgs.lib.hasInfix "web.oidc") (failures (oidcWith { })) == [ ];
assert
  oidcApi.environment.RWORKER_WEB_OIDC_ISSUER_URL == "https://id.example.com/oauth2/openid/rworker";
assert oidcApi.environment.RWORKER_WEB_OIDC_CLIENT_ID == "rworker";
assert oidcApi.environment.RWORKER_WEB_OIDC_ALLOWED_USERS == "alice";
assert oidcApi.environment.RWORKER_WEB_OIDC_ALLOWED_GROUPS == "operators";
assert oidcApi.environment.RWORKER_WEB_OIDC_SCOPES == "openid profile groups_name";
# The secret reaches the service as a credential, never as a value or a store path.
assert
  oidcApi.environment.RWORKER_WEB_OIDC_CLIENT_SECRET_FILE
  == "/run/credentials/rworker-inventory-api.service/oidc-client-secret";
assert
  oidcApi.serviceConfig.LoadCredential == [
    "oidc-client-secret:/run/secrets/rworker-oidc-secret"
  ];
assert oidcApi.serviceConfig.StateDirectory == "rworker-web";
assert builtins.any (package: package.pname or "" == "curl") oidcApi.path;
assert
  builtins.length (
    builtins.filter (nixpkgs.lib.hasInfix "needs allowedUsers or allowedGroups") (
      failures (oidcWith {
        allowedUsers = [ ];
        allowedGroups = [ ];
      })
    )
  ) == 1;
assert
  builtins.length (
    builtins.filter (nixpkgs.lib.hasInfix "must not be in the Nix store") (
      failures (oidcWith {
        clientSecretFile = "/nix/store/x-secret";
      })
    )
  ) == 1;
assert
  builtins.length (
    builtins.filter (nixpkgs.lib.hasInfix "needs an https issuerUrl") (
      failures (oidcWith {
        issuerUrl = "http://id.example.com";
      })
    )
  ) == 1;
pkgs.runCommand "rworker-server-module-check" { } ''
  test -e ${config.systemd.units."rworker-control.socket".unit}
  test -e ${config.systemd.units."rworker-control@.service".unit}
  test -e ${config.systemd.units."rworker-inventory.service".unit}
  test -e ${config.systemd.units."rworker-inventory-api.service".unit}
  test -e ${config.systemd.units."rworker-reaper.service".unit}
  test -e ${config.systemd.units."rworker-github-api.service".unit}
  test -e ${config.systemd.units."rworker-github-reap.timer".unit}
  test -e ${config.systemd.units."nixbot-autoscaler.service".unit}
  test -e ${config.systemd.units."rworker-log-cache.service".unit}
  test -e ${config.systemd.units."rworker-job-events.service".unit}
  test -e ${config.systemd.units."rworker-builder.socket".unit}
  test -e ${config.systemd.units."rworker-builder@.service".unit}
  test -e ${config.systemd.units."rworker-builder-reap.timer".unit}
  grep -q '^ssh-ng://rworker-builder@builder.example.com x86_64-linux /run/secrets/builder-key 1 1 rworker rworker dGVzdA==$' ${
    config.environment.etc."nix/machines".source
  }
  grep -q '^ssh-ng://rworker-builder@builder.example.com?remote-program=arch:aarch64 aarch64-linux /run/secrets/builder-key 1 1 - - dGVzdA==$' ${
    config.environment.etc."nix/machines".source
  }
  touch "$out"
''
