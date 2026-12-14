# The Home Assistant integration (custom_components/rworker), for
# services.home-assistant.customComponents.
{
  lib,
  buildHomeAssistantComponent,
}:
let
  manifest = lib.importJSON ../custom_components/rworker/manifest.json;
in
buildHomeAssistantComponent {
  owner = "pschmitt";
  domain = "rworker";
  inherit (manifest) version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = ../custom_components;
  };

  meta = {
    description = "Home Assistant custom component: rworker";
    homepage = "https://github.com/pschmitt/rworker";
    license = lib.licenses.gpl3Only;
    platforms = lib.platforms.linux;
  };
}
