{ lib, pkgs, ... }:
let
  # Top-level keys seeded into ~/.codex/config.toml when absent. Codex rewrites
  # that file itself (project trust, TUI notices), so it cannot be a read-only
  # store symlink; a choice made later through Codex survives the next switch.
  seeds = {
    model = ''"gpt-6.2-sol"'';
    model_reasoning_effort = ''"medium"'';
  };

  # The deny floor from agent-deny.nix, as forbidden prefix rules. The opencode
  # plugin lets the codex coder bypass its sandbox only when it finds forbidden
  # rules under ~/.codex/rules, because workspace-write blocks git writes,
  # network, nix and ~/.gradle. These also apply to interactive codex runs,
  # where a forbidden command is refused without asking.
  #
  # Its own file: codex appends the approvals you grant to default.rules, so
  # that one stays writable and this one can be a store symlink.
  denyRules = lib.concatMapStrings (
    c:
    let
      words = lib.filter (w: w != "") (lib.splitString " " c);
    in
    "prefix_rule(pattern=${builtins.toJSON words}, decision=\"forbidden\", justification=\"agent deny floor (nixcfg configs/agent-deny.nix)\")\n"
  ) (import ./agent-deny.nix);
in
{
  home.file.".codex/rules/deny.rules".text = denyRules;

  home.activation.codexConfigSeed = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    f="$HOME/.codex/config.toml"
    mkdir -p "$HOME/.codex"
    [ -e "$f" ] || : > "$f"
    # A TOML key belongs to the top level only before the first [table]
    # header, and must also be written there, so check and prepend.
    hasTop() { ${pkgs.gawk}/bin/awk -v k="$1" '/^[[:space:]]*\[/{exit} $0 ~ "^[[:space:]]*"k"[[:space:]]*=" {found=1} END{exit !found}' "$f"; }
    ${lib.concatStrings (
      lib.mapAttrsToList (k: v: ''
        if ! hasTop ${k}; then
          { printf '%s = %s\n' ${k} ${lib.escapeShellArg v}; cat "$f"; } > "$f.tmp" && mv "$f.tmp" "$f"
        fi
      '') seeds
    )}
  '';
}
