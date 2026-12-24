{
  config,
  lib,
  pkgs,
  ...
}:
{
  xdg.dataFile."noctalia-plugins/timeblock".source = ./noctalia-plugins/timeblock;

  # The timeblock plugin keeps its template and today's blocks in one mutable
  # state.json, so it cannot be a store symlink. On a fresh machine, seed it
  # with the day template (no `today`; the plugin rebuilds that from the
  # template). An existing state.json is never touched. Refresh the seed with:
  #   jq 'del(.today)' ~/.local/state/noctalia/plugins/data/bhaswata/timeblock/state.json \
  #     > configs/theming/timeblock-seed.json
  home.activation.timeblockSeed = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    d="${config.xdg.stateHome}/noctalia/plugins/data/bhaswata/timeblock"
    if [ ! -e "$d/state.json" ]; then
      mkdir -p "$d"
      install -m 600 ${./timeblock-seed.json} "$d/state.json"
    fi
  '';

  # The lock screen avatar: noctalia.toml sets `avatar_path = "~/.face"`.
  home.file.".face".source = ./face.png;

  programs.noctalia = {
    enable = true;
    settings = pkgs.replaceVars ./noctalia.toml {
      rofiColorsTemplate = ../rofi/colors-template.rasi;
      pluginsDir = "~/.local/share/noctalia-plugins";
    };
    checkConfig = true;
    # Spawned from niri's `spawn-at-startup` instead of a user unit: xfce also
    # reaches graphical-session.target, and the shell must only run under niri.
    systemd.enable = false;
  };
}
