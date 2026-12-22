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
    ./configs/codex.nix
    ./configs/git.nix
    ./configs/no-mistakes.nix
    ./configs/nushell.nix
    ./configs/nvim.nix
    ./configs/obsidian.nix
    ./configs/herdr.nix
    ./configs/kokoro-server.nix
    ./configs/phonon-tts.nix
    ./configs/onlyoffice.nix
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

  home.file.".codex/AGENTS.md".text = ''
    # Local environment

    - Run Python commands with `uv run --no-project python`.
    - This machine runs NixOS and has full access to Nixpkgs.
    - For SQLite, use Python's standard-library `sqlite3` module or run `nix run nixpkgs#sqlite` for the CLI.
    - The login shell is Nushell, and the Codex shell tool uses Bash. Use `nu -c` for Nushell syntax or functions and `#!/usr/bin/env bash` for Bash script shebangs.
    - Home Manager links managed files under `~` into `/nix/store`. Edit the source in `~/dotfiles/nixcfg`. Use `just test` for temporary activation and `just switch` to apply persistently.
    - `nix-ld` is enabled. If a downloaded Linux binary or Python wheel fails to load, check the missing loader or library against `modules/nix-ld.nix` and look for a Nixpkgs package if needed.
  '';
}
