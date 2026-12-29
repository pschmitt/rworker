# How agents look in the client and the web console: the options of both
# modules (`agentLooks`) and what they become in the environment. Nothing of
# the list is left when the looks are switched off.
{ lib, pkgs }:
let
  inherit (lib) mkOption types;
  name = types.strMatching "[a-z0-9._-]{1,64}";
  agent = types.submodule {
    options = {
      id = mkOption {
        type = name;
        example = "claude-team";
        description = "The agent's name as rworker records it (the AGENT column).";
      };
      kind = mkOption {
        type = types.nullOr name;
        default = null;
        example = "claude";
        description = "The agent it is a variant of, whose icon and color it has unless set here.";
      };
      label = mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "Claude Team";
        description = "Name shown in the web console.";
      };
      icon = mkOption {
        type = types.nullOr types.str;
        default = null;
        example = "U+EC82";
        description = ''
          A Nerd Font glyph, or its code point. The web console has only the glyphs of
          the built-in agents and shows that of `kind` for another one.
        '';
      };
      color = mkOption {
        type = types.nullOr (types.strMatching "#[0-9a-fA-F]{6}");
        default = null;
        example = "#af87ff";
        description = "Color of the icon.";
      };
    };
  };
in
{
  options = {
    enable = mkOption {
      type = types.bool;
      default = true;
      description = "Icons and colors for agents. Off, they are plain names (`RWORKER_AGENT_LOOKS=0`).";
    };
    agents = mkOption {
      type = types.listOf agent;
      default = [ ];
      description = ''
        Looks of agents on top of the built-in ones (Claude, Codex, Antigravity,
        OpenCode and others). `RWORKER_AGENTS_FILE` names the file they end up in.
      '';
    };
  };

  environment =
    cfg:
    if !cfg.enable then
      { RWORKER_AGENT_LOOKS = "0"; }
    else
      lib.optionalAttrs (cfg.agents != [ ]) {
        RWORKER_AGENTS_FILE = toString (
          (pkgs.formats.json { }).generate "rworker-agents.json" (
            map (lib.filterAttrs (_: value: value != null)) cfg.agents
          )
        );
      };
}
