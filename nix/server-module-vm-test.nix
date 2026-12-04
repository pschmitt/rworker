# NixOS VM test of the sandboxed units: the controller's units start with the
# hardening on and run their main paths against a fake OpenStack client, and
# the worker's boot units run against a fake metadata service. A second
# controller with `hardening.enable = false` gives the `systemd-analyze
# security` scores to compare with.
{
  pkgs,
  serverModule,
  workerAccountModule,
  workerControlModule,
}:
let
  properties = {
    "rworker-kind" = "adhoc";
    owner = "operator@laptop";
    host_key = "ssh-ed25519 AAAAexample";
    created_at = "1700000000";
    # Far in the future: the reaper keeps it.
    expires_at = "4102444800";
  };
  fakeWorkers = builtins.toJSON [
    {
      ID = "00000000-0000-0000-0000-000000000001";
      Name = "example-worker";
      Status = "ACTIVE";
      Properties = properties;
    }
  ];
  fakeDetail = builtins.toJSON { inherit properties; };
  # The real client is a large Python closure; the sandbox only has to let it
  # write its cache below XDG_CACHE_HOME, which the fake does too.
  fakeOpenstack = final: _prev: {
    openstackclient = final.writeShellScriptBin "openstack" ''
      cache="''${XDG_CACHE_HOME:-$HOME/.cache}/openstack-fake"
      mkdir -p "$cache"
      date +%s > "$cache/last-call"
      case "$1 $2" in
        "server list")
          cat <<'EOF'
      ${fakeWorkers}
      EOF
          ;;
        "server show")
          cat <<'EOF'
      ${fakeDetail}
      EOF
          ;;
        *) echo '[]' ;;
      esac
    '';
  };
  settings = pkgs.writeText "rworker-test-settings.json" (
    builtins.toJSON {
      adhocPrefix = "example-";
      poolPrefix = "pool-";
      stateDir = "/var/lib/rworker-state";
      bootTimeout = 600;
      adhocGracePeriod = 300;
      adhocMaxTtl = 86400;
      adhocDefaultTtl = 7200;
      adhocMax = 5;
      adhocFlavor = "example.small";
      adhocVolumeSize = 16;
      profiles.standard = { };
      openstackSecretName = "fake";
      openstackSecretFile = "/etc/rworker-test/credentials.json";
    }
  );
  credentials = pkgs.writeText "rworker-test-credentials.json" (
    builtins.toJSON {
      fake.data = {
        auth_url = "fake";
        region = "fake";
        application_credential_id = "fake";
        application_credential_secret = "fake";
      };
    }
  );
  controller =
    { hardening }:
    {
      config,
      lib,
      pkgs,
      ...
    }:
    {
      imports = [ serverModule ];
      nixpkgs.overlays = [ fakeOpenstack ];
      users = {
        groups = {
          rworker = { };
          operator = { };
        };
        users = {
          rworker = {
            isSystemUser = true;
            group = "rworker";
          };
          operator = {
            isNormalUser = true;
            group = "operator";
            # Members of the control group reach the socket.
            extraGroups = [ "rworker" ];
            home = "/home/operator";
          };
        };
      };
      environment.etc = {
        "rworker-test/credentials.json".source = credentials;
        "rworker-test/settings.json".source = settings;
        "rworker-test/builder-keys" = {
          text = "";
          mode = "0644";
        };
      };
      virtualisation.memorySize = 1024;
      services.rworker = {
        enable = true;
        settingsFile = "/etc/rworker-test/settings.json";
        controlHost = "controller";
        reaper.enable = true;
        # Pool units are sandboxed as well; this one only has to start its
        # tools, see the autoscaler probe below.
        autoscaler = {
          enable = true;
          settingsFile = "/etc/rworker-test/settings.json";
          user = "rworker";
          group = "rworker";
          unitName = "pool-autoscaler";
        };
        logCache = {
          operator = "operator";
          identityFile = "/home/operator/.ssh/id_test";
          workerUser = "rworker";
        };
        builderGateway = {
          enable = true;
          authorizedKeysFile = "/etc/rworker-test/builder-keys";
        };
        hardening = {
          enable = hardening;
          readWritePaths = [ "/var/lib/rworker-state" ];
        };
      };
      # The autoscaler would loop on its demand source: run its sandbox with
      # a probe that exercises the tools it calls instead.
      systemd = {
        tmpfiles.rules = [ "d /var/lib/rworker-state 0700 rworker rworker -" ];
        services = {
          pool-autoscaler.wantedBy = lib.mkForce [ ];
          pool-autoscaler-probe =
            let
              autoscaler = config.systemd.services.pool-autoscaler;
            in
            {
              inherit (autoscaler) path;
              environment.XDG_CACHE_HOME = autoscaler.environment.XDG_CACHE_HOME or "/var/cache/unset";
              serviceConfig = autoscaler.serviceConfig // {
                Type = "oneshot";
                Restart = "no";
                ExecStart = pkgs.writeShellScript "pool-probe" ''
                  set -eu
                  openstack server list > /dev/null
                  psql --version
                  curl --version | head -n 1
                  ssh -V
                  touch /var/lib/rworker-state/probe
                '';
              };
            };
        };
      };
    };
  worker =
    { lib, pkgs, ... }:
    {
      imports = [
        workerAccountModule
        workerControlModule
      ];
      virtualisation.memorySize = 1024;
      # The image leaves the name empty for the bootstrap unit to set.
      networking.hostName = lib.mkForce "worker";
      rworker.worker.control = {
        metadataUrl = "http://127.0.0.1:8080/openstack/latest";
        netbird.enable = false;
        tailscale.enable = false;
      };
      environment.etc = {
        "metadata/openstack/latest/meta_data.json".text = builtins.toJSON {
          name = "example-vm";
          uuid = "00000000-0000-0000-0000-000000000000";
          availability_zone = "nova";
          meta = { };
        };
        "metadata/openstack/latest/user_data".text = builtins.toJSON {
          agent_authorized_keys = [ "ssh-ed25519 AAAAexample creator" ];
        };
      };
      systemd.services.fake-metadata = {
        wantedBy = [ "multi-user.target" ];
        before = [ "rworker-bootstrap.service" ];
        serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 -m http.server --bind 127.0.0.1 --directory /etc/metadata 8080";
      };
      systemd.services.rworker-bootstrap.after = [ "fake-metadata.service" ];
    };
in
pkgs.testers.runNixOSTest {
  name = "rworker-server-module-hardening";
  # The controllers overlay a fake OpenStack client onto their own package set.
  node.pkgsReadOnly = false;
  nodes = {
    hardened = controller { hardening = true; };
    plain = controller { hardening = false; };
    inherit worker;
  };
  testScript = ''
    import re

    UNITS = [
        "rworker-inventory", "rworker-inventory-api", "rworker-control@probe",
        "rworker-reaper", "rworker-log-cache", "rworker-job-events",
        "rworker-builder@probe", "rworker-builder-reap", "pool-autoscaler",
    ]
    EXPECT = {
        "NoNewPrivileges": "yes", "ProtectSystem": "strict",
        "ProtectHome": "read-only", "PrivateTmp": "yes", "PrivateDevices": "yes",
        "ProtectKernelTunables": "yes", "ProtectKernelModules": "yes",
        "ProtectControlGroups": "yes", "RestrictNamespaces": "yes",
        "LockPersonality": "yes", "RestrictRealtime": "yes",
        "RestrictSUIDSGID": "yes", "SystemCallArchitectures": "native",
        "CapabilityBoundingSet": "",
    }

    def prop(machine, unit, name):
        return machine.succeed(f"systemctl show -P {name} {unit}.service").strip()

    def score(machine, unit):
        out = machine.succeed(f"systemd-analyze security --no-pager {unit}.service")
        match = re.search(r"Overall exposure level for \S+: ([0-9.]+)", out)
        assert match, out
        return float(match.group(1))

    start_all()
    for machine in (hardened, plain):
        machine.wait_for_unit("multi-user.target")
    worker.wait_for_unit("multi-user.target")

    with subtest("units carry the sandbox"):
        for unit in UNITS:
            for name, value in EXPECT.items():
                got = prop(hardened, unit, name)
                assert got == value, f"{unit}: {name}={got!r}, wanted {value!r}"
            families = prop(hardened, unit, "RestrictAddressFamilies")
            assert "AF_INET6" in families, (unit, families)
            # systemd expands @system-service: an allow list without @mount.
            filters = prop(hardened, unit, "SystemCallFilter").split()
            assert "read" in filters and "mount" not in filters, unit
            unsandboxed = prop(plain, unit, "ProtectSystem")
            assert unsandboxed == "no", (unit, unsandboxed)

    with subtest("inventory refresher runs sandboxed and the client cache is writable"):
        hardened.wait_for_unit("rworker-inventory.service")
        hardened.wait_until_succeeds("ls /run/rworker-inventory | grep -q .")
        hardened.wait_until_succeeds("test -e /var/cache/rworker-inventory/openstack-fake/last-call")
        print(hardened.succeed("ls -la /run/rworker-inventory"))

    with subtest("inventory API answers through its socket"):
        hardened.wait_for_unit("rworker-inventory-api.service")
        hardened.wait_until_succeeds(
            "curl -sf --unix-socket /run/rworker-inventory-api/http.sock http://localhost/v1/workers | grep -q example-worker"
        )

    with subtest("control socket spawns a sandboxed request that lists and edits state"):
        out = hardened.succeed("su -s /bin/sh rworker -c 'rworker profiles --json'")
        assert "standard" in out, out
        hardened.wait_until_succeeds("su -s /bin/sh rworker -c 'rworker ls --json' | grep -q example-worker")

    with subtest("timers and oneshots run to success"):
        for unit in ("rworker-reaper", "rworker-builder-reap", "rworker-log-cache"):
            hardened.succeed(f"systemctl start {unit}.service")
        hardened.succeed("test -d /home/operator/.local/state/rworker")
        hardened.wait_for_unit("rworker-job-events.service")
        hardened.succeed("systemctl is-active rworker-job-events.service")

    with subtest("pool tools work inside the autoscaler sandbox"):
        hardened.succeed("systemctl start pool-autoscaler-probe.service")
        hardened.succeed("test -e /var/cache/pool-autoscaler/openstack-fake/last-call")
        hardened.succeed("test -e /var/lib/rworker-state/probe")

    with subtest("no unit logged a sandbox denial"):
        hardened.fail("journalctl -b -u 'rworker-*' -u pool-autoscaler | grep -Ei 'permission denied|read-only file system|operation not permitted'")

    with subtest("exposure drops with the sandbox"):
        for unit in UNITS:
            before, after = score(plain, unit), score(hardened, unit)
            print(f"systemd-analyze security {unit}: {before} -> {after}")
            assert after < before, (unit, before, after)

    with subtest("worker boot units run sandboxed"):
        worker.wait_for_unit("rworker-bootstrap.service")
        # A oneshot that prints to the serial console, which the test driver
        # does not capture: it must have run to success.
        worker.wait_until_succeeds(
            "systemctl show -P Result rworker-announce-host-key.service | grep -qx success"
        )
        for unit in ("rworker-bootstrap", "rworker-announce-host-key"):
            assert prop(worker, unit, "ProtectSystem") == "strict", unit
            assert prop(worker, unit, "NoNewPrivileges") == "yes", unit
            print(f"systemd-analyze security {unit}: {score(worker, unit)}")
        worker.succeed("grep -q example-vm /run/rworker/metadata.json")
        worker.succeed("grep -q 'ssh-ed25519 AAAAexample' /run/ssh-authorized-keys/rworker")
        worker.succeed("test -s /run/rworker/metadata.json")
  '';
}
