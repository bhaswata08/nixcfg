{
  pkgs,
  inputs,
  ...
}:
let
  # The Rust half of herdr.nvim (configs/nvim/lua/plugins/misc.lua). Herdr has no
  # process-aware key forwarding, so ctrl+h/j/k/l are bound in configs/herdr/config.toml
  # to this helper: it forwards the key into Neovim when the focused pane runs Neovim,
  # and moves Herdr panes otherwise. Built here rather than by the plugin's own
  # `cargo build --release`, since rustup ships without a default toolchain.
  # The rev must match the herdr.nvim commit in configs/nvim/lazy-lock.json.
  herdr-navigator = pkgs.rustPlatform.buildRustPackage {
    pname = "herdr-navigator";
    version = "0.1.0-unstable-2026-06-01";

    src = pkgs.fetchFromGitHub {
      owner = "devxplay";
      repo = "herdr.nvim";
      rev = "deed8496356aab90e1cc364dac4f95d898fa6067";
      hash = "sha256-NmBVVbh/fqwSfKBCrB589fCbzUyEP8wEP7IxD/T5RcE=";
    };

    cargoHash = "sha256-3DTa6VPTUKOSPKwLCXiUmexwhW2P3bBSFsgWXrcw/Po=";
  };

  # Packaged in ./no-mistakes.nix instead of here so the home-manager side
  # (configs/no-mistakes.nix) can build the same derivation for its activation
  # script, which re-installs the daemon unit on switch. See that file for why.
  no-mistakes = pkgs.callPackage ./no-mistakes.nix { };

  # nixpkgs' cargo-setup-hook exports AWS_LC_SYS_USE_SYSTEM=1, so aws-lc-sys
  # (pulled in through ureq) wants a system AWS-LC. Drift's flake does not supply
  # one. Drop this once upstream adds it to its own buildInputs.
  drift = inputs.drift.packages.${pkgs.stdenv.hostPlatform.system}.default.overrideAttrs (old: {
    nativeBuildInputs = (old.nativeBuildInputs or [ ]) ++ [ pkgs.pkg-config ];
    buildInputs = (old.buildInputs or [ ]) ++ [ pkgs.aws-lc ];
    # YouTube sometimes hands out a stream URL that answers 403, and drift kept
    # reusing it for four hours. Fetch a fresh one and retry once before skipping.
    patches = (old.patches or [ ]) ++ [ ./drift-retry-stream.patch ];
  });
in
{
  environment.systemPackages = [
    inputs.pfm.packages.${pkgs.stdenv.hostPlatform.system}.default
    inputs.zen-browser.packages.${pkgs.stdenv.hostPlatform.system}.default
    inputs.qml-niri.packages.${pkgs.stdenv.hostPlatform.system}.default
    # noctalia is not listed here. programs.noctalia already puts its package
    # on the user profile via Home Manager (inputs.noctalia.homeModules.default);
    # an extra copy in systemPackages is unnecessary.
    inputs.herdr.packages.${pkgs.stdenv.hostPlatform.system}.default
    inputs.linear-cli.packages.${pkgs.stdenv.hostPlatform.system}.linear
    drift
    herdr-navigator
    no-mistakes
  ];
}
