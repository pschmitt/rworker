# What a worker image needs to be created and reached by the rworker
# controller (`rworker up`, the autoscaler): it takes its name and the
# creator's SSH keys from the OpenStack metadata service, prints its SSH host
# key to the serial console (the controller pins it from the console log, so
# no key is trusted on first use) and joins NetBird and Tailscale with the
# one-time keys the controller puts into the user-data.
#
# Nothing here carries a secret: every key arrives at boot through the
# user-data and is removed from the worker once used.
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.rworker.worker.control;
  inherit (config.rworker.worker) user jobsDirectory;

  fetchMetadata = pkgs.writeShellApplication {
    name = "rworker-fetch-metadata";
    runtimeInputs = [
      pkgs.coreutils
      pkgs.curl
      pkgs.jq
    ];
    text = ''
      RWORKER_METADATA_URL=${lib.escapeShellArg cfg.metadataUrl}
      ${builtins.readFile ./scripts/fetch-metadata.sh}
    '';
  };

  logReader = pkgs.writeShellApplication {
    name = "rworker-log-reader";
    runtimeInputs = [
      pkgs.bash
      pkgs.coreutils
    ];
    text = ''
      export RWORKER_JOBS_DIR=${jobsDirectory}
      export RWORKER_JOBS_SCRIPT=${../../src/jobs.sh}
      export RWORKER_LOG_EXPORT_SCRIPT=${../../src/job-log-export.sh}
      ${builtins.readFile ./scripts/log-reader.sh}
    '';
  };

  bootstrap = pkgs.writeShellApplication {
    name = "rworker-bootstrap";
    runtimeInputs = [
      config.systemd.package
      fetchMetadata
      pkgs.coreutils
      pkgs.jq
    ];
    text = ''
      WORKER_USER=${lib.escapeShellArg user}
      LOG_READER=${lib.getExe logReader}
      ${builtins.readFile ./scripts/bootstrap.sh}
    '';
  };

  netbirdClient = config.services.netbird.clients.${cfg.netbird.clientName};
  netbirdUp = pkgs.writeShellApplication {
    name = "rworker-netbird-up";
    runtimeInputs = [
      fetchMetadata
      pkgs.coreutils
      pkgs.jq
    ];
    text = ''
      NETBIRD=${lib.getExe netbirdClient.wrapper}
      ${builtins.readFile ./scripts/netbird-up.sh}
    '';
  };

  tailscaleUp = pkgs.writeShellApplication {
    name = "rworker-tailscale-up";
    runtimeInputs = [
      fetchMetadata
      pkgs.coreutils
      pkgs.jq
    ];
    text = ''
      TAILSCALE=${lib.getExe config.services.tailscale.package}
      ${builtins.readFile ./scripts/tailscale-up.sh}
    '';
  };

  # Sandbox of the units below. They run as root, but only talk to the
  # metadata service and to local daemons, and write below /run.
  # Left out on purpose: MemoryDenyWriteExecute (the NetBird and Tailscale
  # clients are Go programs run through wrappers) and any user switch.
  hardening = {
    NoNewPrivileges = true;
    ProtectSystem = "strict";
    ProtectHome = true;
    PrivateTmp = true;
    PrivateDevices = true;
    ProtectKernelTunables = true;
    ProtectKernelModules = true;
    ProtectKernelLogs = true;
    ProtectControlGroups = true;
    ProtectClock = true;
    RestrictNamespaces = true;
    LockPersonality = true;
    RestrictRealtime = true;
    RestrictSUIDSGID = true;
    # D-Bus and the daemons' sockets; the metadata service over IP; netlink
    # for name resolution.
    RestrictAddressFamilies = [
      "AF_UNIX"
      "AF_INET"
      "AF_INET6"
      "AF_NETLINK"
    ];
    SystemCallFilter = [ "@system-service" ];
    SystemCallArchitectures = "native";
    CapabilityBoundingSet = "";
  };

  # A oneshot that reads the metadata service; failures show in the serial
  # console log (`openstack console log show`).
  metadataUnit = {
    wantedBy = [ "multi-user.target" ];
    serviceConfig = hardening // {
      Type = "oneshot";
      RemainAfterExit = true;
      StandardError = "journal+console";
      RuntimeDirectoryMode = "0700";
    };
  };
in
{
  options.rworker.worker.control = {
    metadataUrl = lib.mkOption {
      type = lib.types.str;
      default = "http://169.254.169.254/openstack/latest";
      description = ''
        The OpenStack metadata service. `rworker.metadata=URL` on the kernel
        command line overrides it, for boot tests with a fake service.
      '';
    };

    netbird = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Run a NetBird client and join it with the `netbird_setup_key` from
          the user-data. Without a key in the user-data the join is skipped.
        '';
      };
      clientName = lib.mkOption {
        type = lib.types.str;
        default = "rworker";
        description = "Name of the NetBird client (`services.netbird.clients.<name>`).";
      };
      port = lib.mkOption {
        type = lib.types.port;
        default = 51820;
        description = "WireGuard port of the NetBird client.";
      };
    };

    tailscale = {
      enable = lib.mkOption {
        type = lib.types.bool;
        default = true;
        description = ''
          Run tailscaled and join it with the `tailscale_auth_key` from the
          user-data. Without a key in the user-data the join is skipped.
        '';
      };
      extraUpFlags = lib.mkOption {
        type = lib.types.listOf lib.types.str;
        default = [ ];
        example = [ "--advertise-tags=tag:rworker" ];
        description = "Extra `tailscale up` flags for the join.";
      };
    };
  };

  config = lib.mkMerge [
    {
      environment.systemPackages = [ fetchMetadata ];

      # Each worker is named by its creator; rworker-bootstrap sets that name
      # as the transient hostname at boot.
      networking.hostName = lib.mkDefault "";

      # Keys handed over in the user-data, written at boot. sshd reads them as
      # the target user, so every path component must be traversable by it.
      services.openssh = {
        enable = true;
        authorizedKeysFiles = [ "/run/ssh-authorized-keys/%u" ];
      };

      systemd.services = {
        rworker-bootstrap = lib.recursiveUpdate metadataUnit {
          description = "Take this worker's name and login keys from the metadata service";
          after = [ "network-online.target" ];
          wants = [ "network-online.target" ];
          serviceConfig = {
            ExecStart = lib.getExe bootstrap;
            # It creates /run/rworker and /run/ssh-authorized-keys, which
            # ProtectSystem=strict makes read-only otherwise.
            ReadWritePaths = [ "/run" ];
            RuntimeDirectory = "rworker-bootstrap";
            # A metadata service that does not answer must not hold up the boot.
            TimeoutStartSec = "5min";
          };
        };

        # The controller reads the host key from the console log through the
        # OpenStack API, so it never has to trust a key on first use.
        rworker-announce-host-key = {
          description = "Print the SSH host key to the serial console";
          wantedBy = [ "multi-user.target" ];
          after = [ "sshd.service" ];
          wants = [ "sshd.service" ];
          serviceConfig = hardening // {
            Type = "oneshot";
            StandardOutput = "tty";
            TTYPath = "/dev/ttyS0";
            # The serial console is a device node, which a private /dev lacks.
            PrivateDevices = false;
          };
          path = [ pkgs.coreutils ];
          script = ''
            key=/etc/ssh/ssh_host_ed25519_key.pub
            for _ in $(seq 1 60)
            do
              [[ -s $key ]] && break
              sleep 1
            done
            printf 'NIXBOT-WORKER-HOSTKEY %s\n' "$(cut -d' ' -f1,2 "$key")"
          '';
        };
      };
    }

    (lib.mkIf cfg.netbird.enable {
      # The hardened client registers its DNS resolver with systemd-resolved
      # over D-Bus, which the nixpkgs module allows through a polkit rule.
      security.polkit.enable = lib.mkIf config.services.resolved.enable true;

      services.netbird = {
        enable = true;
        clients = lib.mkForce {
          ${cfg.netbird.clientName} = {
            inherit (cfg.netbird) port;
            environment = {
              NB_ALLOW_SERVER_SSH = "false";
              NB_DISABLE_SSH_CONFIG = "true";
            };
          };
        };
      };

      # Independent of the Tailscale join on purpose: a join that fails or
      # hangs must not delay the other overlay.
      systemd.services.rworker-netbird-up = lib.recursiveUpdate metadataUnit {
        description = "Join NetBird with the setup key from the user-data";
        after = [
          "network-online.target"
          "netbird-${cfg.netbird.clientName}.service"
        ];
        wants = [
          "network-online.target"
          "netbird-${cfg.netbird.clientName}.service"
        ];
        serviceConfig = {
          ExecStart = lib.getExe netbirdUp;
          # The client's daemon socket belongs to the daemon's account and
          # group, which root reaches only with CAP_DAC_OVERRIDE.
          CapabilityBoundingSet = [ "CAP_DAC_OVERRIDE" ];
          RuntimeDirectory = "rworker-netbird";
          TimeoutStartSec = "5min";
        };
      };

      networking.firewall.interfaces.${netbirdClient.interface}.allowedTCPPorts = [ 22 ];
    })

    (lib.mkIf cfg.tailscale.enable {
      services.tailscale = {
        enable = true;
        # Direct paths; DERP relays still work with the port closed upstream.
        openFirewall = true;
        useRoutingFeatures = lib.mkDefault "none";
      };

      systemd.services.rworker-tailscale-up = lib.recursiveUpdate metadataUnit {
        description = "Join Tailscale with the auth key from the user-data";
        after = [
          "network-online.target"
          "tailscaled.service"
        ];
        wants = [ "network-online.target" ];
        requires = [ "tailscaled.service" ];
        serviceConfig = {
          ExecStart = lib.escapeShellArgs (
            [ (lib.getExe tailscaleUp) ] ++ config.services.tailscale.extraUpFlags ++ cfg.tailscale.extraUpFlags
          );
          RuntimeDirectory = "rworker-tailscale";
          # Never hold up the boot or a shutdown for a coordination server.
          TimeoutStartSec = "3min";
        };
      };

      networking.firewall.interfaces.tailscale0.allowedTCPPorts = [ 22 ];
    })
  ];
}
