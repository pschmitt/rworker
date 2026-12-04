{
  bashInteractive,
  cacert,
  coreutils,
  cryptsetup,
  curl,
  dockerTools,
  e2fsprogs,
  git,
  gnugrep,
  lib,
  nix,
  openssh,
  openssl,
  procps,
  python3,
  rsync,
  rworker,
  util-linux,
  # Nix build users (nixbld1..N) in the image: how many builds a daemon with
  # `build-users-group = nixbld` can run at once. Override with
  # `.override { buildUsers = 16; }`.
  buildUsers ? 4,
}:
let
  buildUserNames = map (n: "nixbld${toString n}") (lib.range 1 buildUsers);
  buildUserEntries = lib.concatMapStringsSep "\n" (
    n: "nixbld${toString n}:x:${toString (1100 + n)}:1100:Nix build user:/var/empty:/bin/sh"
  ) (lib.range 1 buildUsers);
in
dockerTools.buildLayeredImage {
  name = "ghcr.io/pschmitt/rworker-lease";
  tag = "latest";
  includeNixDB = true;
  contents = [
    bashInteractive
    cacert
    coreutils
    cryptsetup
    curl
    dockerTools.binSh
    dockerTools.usrBinEnv
    e2fsprogs
    git
    gnugrep
    nix
    openssh
    openssl.bin
    procps
    python3
    rsync
    # `rworker --local` for the lease's own jobs.
    rworker
  ];
  extraCommands = ''
    mkdir -p etc/nix etc/ssh etc/ssl/certs etc/rworker home/rworker root tmp var/empty usr/sbin
    touch etc/rworker/lease-image
    chmod 0700 root home/rworker
    chmod 1777 tmp
    chmod 0555 var/empty
    ln -s ${openssh}/bin/sshd usr/sbin/sshd
    ln -s ${util-linux}/bin/mount bin/mount
    ln -s ${util-linux}/bin/umount bin/umount
    ln -s ca-bundle.crt etc/ssl/certs/ca-certificates.crt
    cat > etc/passwd <<'USERS'
    root:x:0:0:root:/root:/bin/bash
    rworker:x:1000:1000:Worker:/home/rworker:/bin/bash
    sshd:x:1001:1001:SSH privilege separation:/var/empty:/bin/sh
    ${buildUserEntries}
    USERS
    cat > etc/group <<'GROUPS'
    root:x:0:
    rworker:x:1000:
    sshd:x:1001:
    nixbld:x:1100:${lib.concatStringsSep "," buildUserNames}
    GROUPS
    cat > etc/shadow <<'SHADOW'
    root:!:1:0:99999:7:::
    rworker:*:1:0:99999:7:::
    sshd:!:1:0:99999:7:::
    SHADOW
    chmod 0600 etc/shadow
    cat > etc/nsswitch.conf <<'NSS'
    passwd: files
    group: files
    shadow: files
    hosts: files dns
    NSS
    cat > etc/nix/nix.conf <<'NIX'
    experimental-features = nix-command flakes
    build-users-group = nixbld
    sandbox = false
    allowed-users = root rworker
    ssl-cert-file = /etc/ssl/certs/ca-bundle.crt
    NIX
  '';
  fakeRootCommands = ''
    chown 1000:1000 home/rworker
    # The shared job directory of the rworker job tools, setgid for the group.
    mkdir -p var/lib/rworker/jobs
    chown 1000:1000 var/lib/rworker var/lib/rworker/jobs
    chmod 2770 var/lib/rworker/jobs
  '';
  config = {
    Cmd = [ "/bin/bash" ];
    Env = [
      "HOME=/root"
      "PATH=/bin"
      "SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"
      "RWORKER_JOBS_DIR=/var/lib/rworker/jobs"
    ];
    Labels = {
      "org.opencontainers.image.source" = "https://github.com/pschmitt/rworker";
      "org.opencontainers.image.description" = "rworker GitLab CI lease runtime";
    };
  };
}
