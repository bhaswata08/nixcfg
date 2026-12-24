# Commands no headless coding agent may run, as argument prefixes. This is
# data, not a module: antigravity.nix turns each entry into an agy
# `command(<prefix>)` deny rule, and codex.nix turns it into a codex
# `prefix_rule(..., decision="forbidden")`. One list, so the coder seat has
# the same floor whichever plan it lands on.
#
# Both agents run the coder without a sandbox (agy with
# --dangerously-skip-permissions, codex with
# --dangerously-bypass-approvals-and-sandbox), and both still enforce these:
#   agy 1.1.19 (2026-09-07): "Permission denied for command(echo X). Matches
#     user-configured deny rule."
#   codex 0.177.4 (2026-12-22): "policy forbids commands starting with
#     `touch x`", also when the model wraps it in `bash -lc '...'`.
#
# It catches accidents, not intent. Both agents may run node, python and
# friends, so anything here is still reachable through an interpreter.
#
# Matching is by argument prefix, so `git push` covers
# `git push --force origin main` but nothing rewrites the command first. A
# rule cannot match a flag that appears in an arbitrary position, which is
# why these name whole verbs rather than trying to catch `curl -d`.
[
  # privilege escalation
  "sudo"
  "doas"
  "su"

  # publishing, and history rewrites that lose work
  "git push"
  "git reset --hard"
  "git clean"
  "git rebase"
  "git filter-branch"
  "gh pr create"
  "gh pr merge"
  "gh release"
  "gh repo delete"
  "npm publish"

  # destructive filesystem operations
  "rm -rf"
  "rm -r"
  "dd"
  "mkfs"
  "chown"
  "chmod -R"

  # the machine itself
  "shutdown"
  "reboot"
  "systemctl"
  "nix-collect-garbage"
  "nixos-rebuild"

  # reaching other hosts
  "ssh"
  "scp"
  "rsync"
]
