{
  description = "Client for ad-hoc build workers: disposable, encrypted OpenStack VMs";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    # Builds the dependencies in their own derivation, so CI caches and hosts
    # reuse them instead of recompiling every crate on each change.
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      crane,
    }:
    let
      packageFor = pkgs: pkgs.callPackage ./nix/package.nix { craneLib = crane.mkLib pkgs; };
      eachSystem = flake-utils.lib.eachSystem [ "x86_64-linux" "aarch64-linux" ] (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          rworker = packageFor pkgs;
          # Both outputs below use it: evaluate the NixOS system once.
          server-module = import ./nix/server-module-check.nix {
            inherit nixpkgs system;
            serverModule = self.nixosModules.default;
          };
        in
        {
          packages = {
            default = rworker;
            inherit rworker server-module;
            # The Home Assistant integration (custom_components/rworker).
            rworker-home-assistant = pkgs.callPackage ./nix/home-assistant-component.nix { };
            # The client alone, without the controller code.
            client = rworker.override { server = false; };
            rworker-mcp = rworker.mcp;
            lease-image = pkgs.callPackage ./nix/lease-image.nix { inherit rworker; };
            client-image = pkgs.callPackage ./nix/client-image.nix { inherit rworker; };
          };

          apps.default = {
            type = "app";
            program = "${rworker}/bin/rworker";
          };

          # The package build runs the unit tests.
          checks = {
            inherit rworker server-module;
            # Boots the sandboxed controller and worker units in VMs (needs
            # the nixos-test system feature; runs without KVM, slowly).
            server-module-vm = import ./nix/server-module-vm-test.nix {
              inherit pkgs;
              serverModule = self.nixosModules.default;
              workerAccountModule = ./nix/worker/account.nix;
              workerControlModule = self.nixosModules.workerControl;
            };
            inventory-cache =
              pkgs.runCommand "rworker-inventory-cache-test"
                {
                  nativeBuildInputs = [
                    rworker.websocketCurl
                    pkgs.python3
                  ];
                }
                ''
                  python3 ${./tests/server-parity/inventory-cache.py} ${rworker.unwrapped}/bin/rworker
                  touch "$out"
                '';
            github-leases =
              pkgs.runCommand "rworker-github-leases-test"
                {
                  nativeBuildInputs = [
                    pkgs.openssl
                    pkgs.python3
                  ];
                }
                ''
                  python3 ${./tests/server-parity/github-leases.py} ${rworker.unwrapped}/bin/rworker
                  touch "$out"
                '';
            web-console = pkgs.runCommand "rworker-web-console-test" { nativeBuildInputs = [ pkgs.nodejs ]; } ''
              mkdir -p src tests
              cp -r ${./src/web} src/web
              cp -r ${./tests/web} tests/web
              node --test tests/web/*.test.mjs
              touch "$out"
            '';
            github-app-token =
              pkgs.runCommand "rworker-github-app-token-test" { nativeBuildInputs = [ pkgs.python3 ]; }
                ''
                  python3 ${./tests/github-app-token.py} ${./scripts/github-app-token.py}
                  touch "$out"
                '';
            # The Home Manager module, evaluated against stand-ins for the two
            # Home Manager options it sets, and its configured wrapper built
            # and asked for its settings.
            hm-module =
              let
                evalWith =
                  agentLooks:
                  nixpkgs.lib.evalModules {
                    modules = [
                      self.homeModules.default
                      {
                        options.home = {
                          packages = nixpkgs.lib.mkOption { type = nixpkgs.lib.types.listOf nixpkgs.lib.types.package; };
                          shellAliases = nixpkgs.lib.mkOption { type = nixpkgs.lib.types.attrsOf nixpkgs.lib.types.str; };
                        };
                        config = {
                          _module.args.pkgs = pkgs;
                          programs.rworker = {
                            enable = true;
                            controlHost = "control.example.com";
                            publicKeyFile = "/keys/id_test.pub";
                            icons = false;
                            sshControlMaster = false;
                            nixCache.awsCredentialsFile = "/run/secrets/aws";
                            mcp.enable = true;
                            aliases = [ "rk" ];
                            inherit agentLooks;
                          };
                        };
                      }
                    ];
                  };
                cfg =
                  (evalWith {
                    agents = [
                      {
                        id = "claude-team";
                        kind = "claude";
                        color = "#af87ff";
                      }
                    ];
                  }).config;
                wrapperOf = agentLooks: "${(evalWith agentLooks).config.programs.rworker.finalPackage}/bin/rworker";
                client = cfg.programs.rworker.finalPackage;
              in
              assert cfg.home.shellAliases.rk == "rworker";
              assert builtins.length cfg.home.packages == 2;
              pkgs.runCommand "rworker-hm-module-check" { } ''
                wrapper=${client}/bin/rworker
                grep -q 'RWORKER_HOST.*control.example.com' $wrapper
                grep -q 'RWORKER_KEY.*/keys/id_test.pub' $wrapper
                grep -q 'RWORKER_ICONS.*0' $wrapper
                grep -q 'RWORKER_AWS_CREDENTIALS_FILE.*/run/secrets/aws' $wrapper
                # sshControlMaster is the package's own wrapper, which this one runs.
                grep -q 'RWORKER_SSH_CONTROL_MASTER.*0' "$(grep -o '/nix/store/[^"]*/bin/rworker' $wrapper)"
                grep -q -- '--rworker ${client}/bin/rworker' ${cfg.programs.rworker.mcp.finalPackage}/bin/rworker-mcp
                $wrapper __spec | grep -q '^action up '
                # The looks of agents: configured, left alone and switched off
                $wrapper __agent-colors | grep -q 'laude-team.*175;135;255'
                ${wrapperOf { }} __agent-colors | grep -q '217;119;87'
                ! grep -q RWORKER_AGENT ${wrapperOf { }}
                off=${
                  wrapperOf {
                    enable = false;
                    agents = [ { id = "claude-team"; } ];
                  }
                }
                test -z "$($off __agent-colors)"
                ! grep -q RWORKER_AGENTS_FILE $off
                test -e ${client}/share/zsh/site-functions/_rworker
                touch $out
              '';
            mcp =
              pkgs.runCommand "rworker-mcp-test"
                {
                  nativeBuildInputs = [ pkgs.python3 ];
                }
                ''
                  cp -r ${./mcp} mcp
                  cp -r ${./tests} tests
                  python3 tests/mcp/test-rworker-mcp.py
                  # The unit test fakes the SDK. Start the packaged server
                  # against the real one and list its tools, so a broken
                  # import or tool signature fails here. Keep its stdin open
                  # until the tools/list reply arrives: on EOF the server
                  # may drop a request it has not answered yet.
                  coproc server {
                    ${rworker.mcp}/bin/rworker-mcp --rworker ${pkgs.coreutils}/bin/true
                  }
                  printf '%s\n' \
                    '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"check","version":"0"}}}' \
                    '{"jsonrpc":"2.0","method":"notifications/initialized"}' \
                    '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' \
                    >&"''${server[1]}"
                  while IFS= read -r -t 60 line <&"''${server[0]}"; do
                    case $line in
                      *'"id":2,'*)
                        printf '%s\n' "$line" > tools.json
                        break
                        ;;
                    esac
                  done
                  pid=$server_PID
                  eval "exec ''${server[1]}>&-"
                  wait "$pid" || true
                  grep -q '"exec_ephemeral"' tools.json
                  touch $out
                '';
            # The worker image's controller units build (and their scripts
            # pass shellcheck).
            worker-control =
              let
                worker = nixpkgs.lib.nixosSystem {
                  modules = [
                    self.nixosModules.workerImageOpenStack
                    {
                      nixpkgs.hostPlatform = system;
                      system.stateVersion = "26.11";
                    }
                  ];
                };
                units = map (name: worker.config.systemd.units."${name}.service".unit) [
                  "rworker-bootstrap"
                  "rworker-announce-host-key"
                  "rworker-netbird-up"
                  "rworker-tailscale-up"
                ];
              in
              assert worker.config.systemd.services.rworker-bootstrap.serviceConfig.ProtectSystem == "strict";
              assert worker.config.systemd.services.rworker-bootstrap.serviceConfig.NoNewPrivileges;
              assert worker.config.systemd.services.rworker-netbird-up.serviceConfig.NoNewPrivileges;
              assert worker.config.systemd.services.rworker-tailscale-up.serviceConfig.NoNewPrivileges;
              assert worker.config.systemd.services.rworker-announce-host-key.serviceConfig.NoNewPrivileges;
              pkgs.runCommand "rworker-worker-control-check" { } ''
                ${pkgs.lib.concatMapStringsSep "\n" (unit: "test -e ${unit}") units}
                touch $out
              '';
          };

          formatter = pkgs.nixfmt;

          devShells.default = pkgs.mkShell {
            inputsFrom = [ rworker ];
            packages = with pkgs; [
              cargo
              rustc
              clippy
              rustfmt
              cargo-deny
              rust-analyzer
              nixfmt
              statix
              deadnix
              rworker.websocketCurl
              python3
              nodejs
            ];
          };
        }
      );
    in
    eachSystem
    // {
      circus.consumerBuilds.nixos-config = {
        repository = "pschmitt/nixos-config";
        ref = "main";
        input = "rworker";
        follows = [
          "nixpkgs"
          "flake-utils"
        ];
        packages.aarch64-linux = [
          "rworker"
          "rworker-mcp"
        ];
      };

      # Expose both Linux architectures to Circus.
      hydraJobs = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (system: {
        packages = self.packages.${system};
        # The VM test needs the kvm and nixos-test features. Only the x86_64
        # KVM pool has them: the GitHub ARM runners have no /dev/kvm, so the
        # aarch64 copy would sit in the queue forever.
        checks =
          if system == "x86_64-linux" then
            self.checks.${system}
          else
            removeAttrs self.checks.${system} [ "server-module-vm" ];
      });

      overlays.default = final: prev: {
        rworker = packageFor prev;
        # pkgs.home-assistant-custom-components.rworker
        home-assistant-custom-components = prev.home-assistant-custom-components // {
          rworker = final.callPackage ./nix/home-assistant-component.nix { };
        };
      };

      nixosConfigurations.rworker = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          self.nixosModules.workerImageOpenStack
          { system.stateVersion = "26.11"; }
        ];
      };

      nixosModules = {
        workerImage =
          { lib, pkgs, ... }:
          {
            imports = [
              ./nix/worker/account.nix
              ./nix/worker/disk.nix
              ./nix/worker/image.nix
            ];
            rworker.worker.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
          };

        # Joins a worker image to an rworker controller: name, login keys and
        # host key from OpenStack, NetBird and Tailscale with one-time keys.
        workerControl = ./nix/worker/control.nix;

        workerImageOpenStack = {
          imports = [
            self.nixosModules.workerImage
            self.nixosModules.workerControl
            ./nix/worker/standalone.nix
          ];
        };

        default =
          { lib, pkgs, ... }:
          {
            imports = [ ./nix/server-module.nix ];
            services.rworker.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
          };
      };

      # programs.rworker; this flake's package is the default.
      homeModules.default =
        { lib, pkgs, ... }:
        {
          imports = [ ./nix/hm-module.nix ];
          programs.rworker.package = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.default;
        };
      homeModules.rworker = self.homeModules.default;
      homeManagerModules = self.homeModules;
    };
}
