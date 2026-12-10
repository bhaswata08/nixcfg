{
  config,
  ...
}:
{
  imports = [
    ./configs/theming/misc.nix
    ./configs/theming/niri.nix
    ./configs/theming/noctalia.nix
    ./configs/theming/themes.nix
    ./configs/antigravity.nix
    ./configs/opencode.nix
    ./configs/claude.nix
    ./configs/git.nix
    ./configs/no-mistakes.nix
    ./configs/nushell.nix
    ./configs/nvim.nix
    ./configs/obsidian.nix
    ./configs/herdr.nix
    ./configs/kokoro-server.nix
    ./configs/phonon-tts.nix
    ./configs/wezterm.nix
    ./configs/worklog.nix
    ./configs/programs.nix
    ./configs/rofi.nix
    ./configs/starship.nix
    ./configs/xdg-defaults.nix
    ./configs/zen.nix
  ];
  gtk.gtk4.theme = config.gtk.theme;
  home.username = "bhaswata";
  home.homeDirectory = "/home/bhaswata";
  home.stateVersion = "25.11";
}
