# The OpenStack image: a GPT disk with only an ESP. systemd-boot loads the
# kernel and the netboot initrd, which carries the whole system as squashfs
# (installer/netboot). Nothing else on the disk is unencrypted; disk.nix
# adds the encrypted data partition at boot.
{
  config,
  lib,
  modulesPath,
  pkgs,
  ...
}:
let
  inherit (pkgs.stdenv.hostPlatform) efiArch;
  inherit (config.system) build;
  entry = "rworker";
in
{
  imports = [
    "${modulesPath}/installer/netboot/netboot.nix"
    "${modulesPath}/image/repart.nix"
  ];

  netboot.squashfsCompression = "zstd -Xcompression-level 6";

  # Newer nixpkgs gives makeInitrdNG a `symlinks ? { }` argument, but
  # callPackage fills it with the `symlinks` package, so netboot.nix's call
  # (which does not pass it) breaks the initrd build ("expected a map").
  # Pass it ourselves where the argument exists. Drop this once
  # NixOS/nixpkgs#603137 is merged.
  system.build.netbootRamdisk = lib.mkForce (
    pkgs.makeInitrdNG (
      {
        inherit (config.boot.initrd) compressor compressorArgs;
        prepend = [ "${build.initialRamdisk}/initrd" ];
        contents = [
          {
            source = build.squashfsStore;
            target = "/nix-store.squashfs";
          }
        ];
      }
      # pkgs.makeInitrdNG is a half-applied callPackage, so read the argument
      # list from the file itself.
      // lib.optionalAttrs (
        lib.functionArgs (import "${pkgs.path}/pkgs/build-support/kernel/make-initrd-ng.nix") ? symlinks
      ) { symlinks = { }; }
    )
  );

  # netboot also claims the image options for its kexec tarball; the disk
  # image is what we ship.
  system.build.image = lib.mkForce config.image.repart.image;
  image = {
    extension = lib.mkForce "raw";
    filePath = lib.mkForce config.image.fileName;

    repart = {
      enable = true;
      name = "rworker";
      partitions."00-esp" = {
        contents = {
          "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source =
            "${pkgs.systemd}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
          "/EFI/${entry}/kernel".source = "${build.kernel}/${config.system.boot.loader.kernelFile}";
          "/EFI/${entry}/initrd".source = "${build.netbootRamdisk}/initrd";
          "/loader/loader.conf".source = pkgs.writeText "loader.conf" ''
            timeout 0
            default ${entry}.conf
          '';
          "/loader/entries/${entry}.conf".source = pkgs.writeText "${entry}.conf" ''
            title ${entry}
            linux /EFI/${entry}/kernel
            initrd /EFI/${entry}/initrd
            options init=${build.toplevel}/init ${toString config.boot.kernelParams}
          '';
        };
        repartConfig = {
          Type = "esp";
          Format = "vfat";
          Label = "ESP";
          SizeMinBytes = "2G";
        };
      };
    };
  };
}
