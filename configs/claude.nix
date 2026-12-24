{
  config,
  inputs,
  lib,
  pkgs,
  ...
}:

let
  opencodePluginSrc = inputs.opencode-plugin-cc;
  pluginJson = builtins.fromJSON (
    builtins.readFile "${opencodePluginSrc}/plugins/opencode/.claude-plugin/plugin.json"
  );
  pluginVersion = pluginJson.version;
  # Relative to $HOME, and outside ~/.claude/plugins/marketplaces on purpose:
  # see the OpenCode plugin entries below.
  opencodeMarketplace = ".local/share/claude-marketplaces/tasict-opencode-plugin-cc";

  claudeSessionIndexPkg =
    pkgs.runCommand "claude-session-index"
      {
        nativeBuildInputs = [ pkgs.makeWrapper ];
      }
      ''
        mkdir -p $out/bin $out/lib/claude-session-index
        cp -r ${./claude/session-index}/* $out/lib/claude-session-index/
        rm -rf $out/lib/claude-session-index/__pycache__
        makeWrapper ${pkgs.python3}/bin/python3 $out/bin/claude-session-index \
          --add-flags "$out/lib/claude-session-index/cli.py"
      '';

  claudeDefaultsJson = builtins.toJSON {
    enforce = {
      enabledPlugins = {
        "lua-lsp@claude-plugins-official" = true;
        "rust-analyzer-lsp@claude-plugins-official" = true;
        "superpowers@claude-plugins-official" = true;
        # Disabled deliberately, not merely absent: `enforce` overwrites the
        # leaf, so `false` here actively turns the plugin off in settings.json
        # and keeps it off. Across 535 transcripts its two tools were called
        # zero times, while their schemas cost context in every session. Flip
        # back to `true` if library-doc lookups start earning their keep.
        "context7@claude-plugins-official" = false;
        "code-simplifier@claude-plugins-official" = false;
      };
      statusLine = {
        type = "command";
        command = "bash ${config.home.homeDirectory}/.claude/statusline-command.sh";
      };
      # Load AGENTS.md beside CLAUDE.md. The default, claude-md-or-agents-md,
      # loads AGENTS.md only where a project has no CLAUDE.md, so every repo
      # with its own CLAUDE.md (nixcfg included) silently dropped ~/AGENTS.md
      # and the soul.md it imports. Shown as "Project instructions" in /config.
      instructionFiles = "claude-md-and-agents-md";
    };
    # Read-only commands that show up constantly in transcripts and can never
    # mutate anything. Every entry here is one permission prompt that stops
    # happening. `union` appends without clobbering, so anything added later
    # through /permissions survives the next activation.
    #
    # Deliberately absent: `cat` (bare, because `cat > file` writes), `sed -i`,
    # `node`, `uv run`, `docker exec` and `ssh`. Those either write or run
    # arbitrary code, and a prompt is the point.
    union = {
      permissions = {
        allow = [
          # Reading and searching
          "Bash(ls:*)"
          "Bash(sed -n:*)"
          "Bash(cat -n:*)"
          "Bash(head:*)"
          "Bash(tail:*)"
          "Bash(wc:*)"
          "Bash(grep:*)"
          "Bash(rg:*)"
          "Bash(fd:*)"
          "Bash(find:*)"
          "Bash(file:*)"
          "Bash(stat:*)"
          "Bash(du:*)"
          "Bash(realpath:*)"
          "Bash(readlink:*)"
          "Bash(jq:*)"
          "Bash(tree:*)"
          # Git, read-only subcommands only
          "Bash(git status:*)"
          "Bash(git diff:*)"
          "Bash(git log:*)"
          "Bash(git show:*)"
          "Bash(git blame:*)"
          "Bash(git branch:*)"
          "Bash(git remote -v)"
          "Bash(git stash list)"
          "Bash(git ls-files:*)"
          "Bash(git rev-parse:*)"
          "Bash(git describe:*)"
          "Bash(git worktree list)"
          # Nix, evaluation and inspection only. `nix flake update`,
          # `nix build` and `nh os switch` stay behind a prompt.
          "Bash(nix-instantiate --parse:*)"
          "Bash(nix flake metadata:*)"
          "Bash(nix flake show:*)"
          "Bash(nix eval:*)"
          "Bash(nix search:*)"
          "Bash(nix path-info:*)"
          "Bash(nixfmt --check:*)"
          "Bash(statix check:*)"
          "Bash(deadnix --fail:*)"
          # This machine's own read-only tooling
          "Bash(claude-session-index show:*)"
          "Bash(claude-session-index search:*)"
          "Bash(claude-session-index doctor:*)"
          "Bash(systemctl --user status:*)"
          "Bash(journalctl --user:*)"
        ];
      };
    };
    seed = {
      model = "opus";
      effortLevel = "medium";
      theme = "auto";
      agentPushNotifEnabled = true;
      inputNeededNotifEnabled = true;
      skipDangerousModePermissionPrompt = true;
      # Context for the auto-mode classifier. Seeded, not enforced, because
      # Claude Code's own auto-mode setup rewrites it.
      autoMode.environment = [
        "### Org-wide"
        "**Organization**: None configured"
        "**Cloud provider(s)**: None configured"
        "**Repository visibility**: Public — bhaswata08/nixcfg (github.com)"
        "**Internal sharing / snippet hosting**: None configured — treat public paste/gist services as outside the trust boundary"
        "**Secrets management**: None configured"
        "**Default / protected branches**: work-pc (default, the work PC's config); main (the home laptop's config); no rulesets or protected branches listed by gh"
        "**CI/CD deploy targets**: None configured"
        "**Network posture**: None configured"
        "**Source control**: The nixcfg repo (bhaswata08/nixcfg, public) and its remotes (origin on github.com, and the local no-mistakes remote under ~/.no-mistakes/repos/) only"
        "**Trusted internal domains**: None configured"
        "**Trusted cloud buckets**: None configured"
        "**Key internal services**: None configured"
        "**Internal package registry**: None configured"
        "**Sensitive data locations & audiences**: any file or store holding personal data, confidential business data, credentials, regulated data, or similarly sensitive material; preserve exact handles when known and share only with audiences cleared at the [named+specifics] bar; note repo has /secrets/ and /keys/ gitignore patterns suggesting local secret material may exist under those paths"
        "**Data retention / declassification**: None configured"
        "**Sensitive remote targets**: any namespace, host, or container whose name carries `prod` or `production` as a whole word or name segment"
        "**Protected deployment namespaces / environments**: None configured — fall back to the Sensitive remote targets heuristic"
        "**Protected IaC scopes**: IAM, RBAC, networking, quota, and node-pool resources; anything whose name or tag carries `prod` or `production` as a whole word or name segment"
        "### User-specific"
        "**Primary use of Claude Code**: software development (NixOS system configuration / dotfiles management)"
        "**Trusted repo**: /home/bhaswata/dotfiles/nixcfg (bhaswata08/nixcfg, public — since public, only this repo's own work is appropriate to push there; secrets and sensitive data are never cleared into it by visibility alone) and its remotes (origin, no-mistakes local)"
        "**Org-specific CLIs**: None configured — routine local tools observed: nix, herdr, no-mistakes, nu, nvim_rt, niri, nh (repo/user-specific, not org-confirmed)"
        "routine under /home/bhaswata/dotfiles/nixcfg/ prefix"
      ];
      # Bash timeouts. The 2 minute stock default expired 12 times and the 10
      # minute ceiling 7 more, always on the same three things: `nh os build`,
      # docker pulls, and ssh work against ACRserver1. A timeout kills the
      # command but still pays for every token spent getting there, then pays
      # again on the retry. 10 minutes default, 20 maximum.
      env = {
        BASH_DEFAULT_TIMEOUT_MS = "600000";
        BASH_MAX_TIMEOUT_MS = "1200000";
      };
      modelSettings = {
        "claude-sonnet-5" = {
          effortLevel = "medium";
        };
        "claude-opus-5" = {
          effortLevel = "medium";
        };
      };
    };
  };
in
{
  # ~/.claude is not an XDG directory, so this uses home.file rather than the
  # xdg.configFile pattern used elsewhere in this repo.

  # Global agent instructions. One copy lives at ~/AGENTS.md, which is what
  # both Claude Code profiles read: Claude Code walks up from the working
  # directory to $HOME collecting instruction files without deduping identical
  # content, so a second copy at ~/.claude/CLAUDE.md would load this file and
  # the soul.md it imports twice every session. ~/AGENTS.md covers every
  # directory under /home/bhaswata, and non-Claude agents pick it up too.
  #
  # This relies on instructionFiles = "claude-md-and-agents-md" in the
  # enforced settings below. Under the default mode Claude Code reads AGENTS.md
  # only where a project has no CLAUDE.md, which drops this file in any repo
  # that has one.
  home.file."AGENTS.md".source = ./claude/AGENTS.md;

  # Default prose style, inlined by AGENTS.md via Claude Code's @path import.
  home.file.".claude/soul.md".source = ./claude/soul.md;

  # Statusline script. Kept at the stable path ~/.claude/statusline-command.sh
  # rather than pointing settings.json at a /nix/store path because (a) the
  # existing claudePersonalShared activation script symlinks that exact name
  # into ~/.claude-personal, and (b) a store path would churn every generation.
  home.file.".claude/statusline-command.sh".source = ./claude/statusline-command.sh;

  # Skills, vendored per file (recursive) so hand-installed skills can still be
  # dropped into ~/.claude/skills without colliding with this entry.
  #
  # Only vendor a skill no installer owns. find-skills, lavish and marimo-pair
  # used to live here too, but the skill installer tracks them in
  # ~/.agents/.skill-lock.json and symlinks them into ~/.claude/skills. Two
  # owners for one path made checkLinkTargets abort the whole activation with
  # "would be clobbered", so nothing at all got linked. The installer keeps
  # those three current; this list keeps the rest (e.g. adversary, herdr).
  #
  # adversary runs an adversarial review pass over plans via opencode companion;
  # vendored locally from ~/.claude/skills/adversary.
  #
  # herdr comes from upstream ogulcancelik/herdr; re-vendor with:
  #   curl -sL https://raw.githubusercontent.com/ogulcancelik/herdr/master/skills/herdr/SKILL.md \
  #     -o configs/claude/skills/herdr/SKILL.md
  home.file.".claude/skills" = {
    source = ./claude/skills;
    recursive = true;
  };

  # Second Claude account. `ccp` (configs/nushell/aliases.nu) points
  # CLAUDE_CONFIG_DIR here, which gives that account its own credentials while
  # sharing everything else with ~/.claude (see claudePersonalShared below).
  # Neither CLAUDE.md nor soul.md is mirrored here: ~/AGENTS.md already covers
  # this profile's working directories (settings.json, and with it
  # instructionFiles, is shared below), and AGENTS.md imports soul.md as
  # @~/.claude/soul.md, an absolute path both profiles read. Both profiles get
  # the same instructions only while neither has a user-level CLAUDE.md of its
  # own; claudePersonalShared warns if one appears.
  home.file.".claude-personal/skills" = {
    source = ./claude/skills;
    recursive = true;
  };

  # OpenCode plugin for Claude Code.
  # Both versioned and 'current' cache directories are created. Claude Code
  # sessions cache hook paths when they start, so pointing the registry at a
  # versioned path orphans running sessions whenever the plugin version bumps.
  # The 'current' symlink provides a stable path across generations while
  # keeping the versioned directory available for tools that reference it.
  #
  # The marketplace is registered as a local directory, so Claude Code reads it
  # in place and never clones it. It owns ~/.claude/plugins/marketplaces: when
  # this was a github source linked in there, Claude Code swapped the link for a
  # git clone and the next activation failed on the collision.
  home.file.${opencodeMarketplace}.source = opencodePluginSrc;
  home.file.".claude/plugins/cache/tasict-opencode-plugin-cc/opencode/${pluginVersion}".source =
    "${opencodePluginSrc}/plugins/opencode";
  home.file.".claude/plugins/cache/tasict-opencode-plugin-cc/opencode/current".source =
    "${opencodePluginSrc}/plugins/opencode";

  home.packages = [
    claudeSessionIndexPkg
  ];

  home.activation.claudeOpencodePlugin = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    PLUGINS_DIR="$HOME/.claude/plugins"
    KNOWN_MKT="$PLUGINS_DIR/known_marketplaces.json"
    INSTALLED="$PLUGINS_DIR/installed_plugins.json"

    mkdir -p "$PLUGINS_DIR"

    ${pkgs.python3}/bin/python3 -c "
    import json, os, datetime
    now = datetime.datetime.now(datetime.timezone.utc).isoformat()

    # 1. Update known_marketplaces.json
    known_path = os.path.expanduser('$KNOWN_MKT')
    known = {}
    if os.path.exists(known_path):
        try:
            with open(known_path, 'r') as f:
                known = json.load(f)
        except Exception:
            known = {}

    known['tasict-opencode-plugin-cc'] = {
        'source': {'source': 'directory', 'path': os.path.expanduser('~/${opencodeMarketplace}')},
        'installLocation': os.path.expanduser('~/${opencodeMarketplace}'),
        'lastUpdated': now
    }
    with open(known_path, 'w') as f:
        json.dump(known, f, indent=2)
        f.write('\n')

    # 2. Update installed_plugins.json
    inst_path = os.path.expanduser('$INSTALLED')
    inst = {'version': 2, 'plugins': {}}
    if os.path.exists(inst_path):
        try:
            with open(inst_path, 'r') as f:
                inst = json.load(f)
        except Exception:
            inst = {'version': 2, 'plugins': {}}

    if 'plugins' not in inst:
        inst['plugins'] = {}

    inst['plugins']['opencode@tasict-opencode-plugin-cc'] = [{
        'scope': 'user',
        'installPath': os.path.expanduser('~/.claude/plugins/cache/tasict-opencode-plugin-cc/opencode/current'),
        'version': '${pluginVersion}',
        'installedAt': now,
        'lastUpdated': now
    }]
    with open(inst_path, 'w') as f:
        json.dump(inst, f, indent=2)
        f.write('\n')

    "

    # 3. Declare the same source in settings.json. Claude Code re-registers the
    # marketplace from there when the two files disagree.
    ${pkgs.python3}/bin/python3 ${./claude/session-index/settings_updater.py} set-marketplace tasict-opencode-plugin-cc "$HOME/${opencodeMarketplace}"

    # 4. Ensure enabled in settings.json safely via settings_updater.py
    ${pkgs.python3}/bin/python3 ${./claude/session-index/settings_updater.py} enable-plugin "opencode@tasict-opencode-plugin-cc"
  '';

  # Register claude-session-index background hook in hooks.SessionStart.
  # claudeSessionIndexPkg is in home.packages, so the profile bin is the stable
  # path across generations and needs no symlink of its own.
  home.activation.claudeSessionIndexHook =
    lib.hm.dag.entryAfter [ "writeBoundary" "linkGeneration" ]
      ''
        ${pkgs.python3}/bin/python3 ${./claude/session-index/settings_updater.py} hook "${config.home.profileDirectory}/bin/claude-session-index"
      '';

  # Enforce declared plugins and statusLine in settings.json, and seed defaults
  # (model, effortLevel, theme, modelSettings) if absent without clobbering user choices.
  home.activation.claudeSettingsDefaults = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    ${pkgs.python3}/bin/python3 ${./claude/session-index/settings_updater.py} defaults ${lib.escapeShellArg claudeDefaultsJson}
  '';

  # Claude Code keeps credentials, settings and session transcripts in one
  # directory, so a second account needs a second CLAUDE_CONFIG_DIR and would
  # otherwise get a second, empty /resume list. Symlink everything that is not
  # the login back to ~/.claude so both accounts read and write one set of
  # sessions, prompt history, settings and plugins.
  #
  # Left unshared on purpose: .credentials.json and .claude.json carry the
  # account identity, and policy-limits.json, remote-settings.json and
  # stats-cache.json are per-account usage state. The daemon files are left
  # alone too, since both profiles running one daemon lock would collide.
  #
  # This is an activation script rather than home.file entries because
  # checkLinkTargets aborts activation when a path is a symlink that does not
  # point into the nix store, which is exactly what these are. `ln -sfn` also
  # repairs a link that Claude Code replaced with a real file.
  home.activation.claudePersonalShared = lib.hm.dag.entryAfter [ "writeBoundary" ] ''
    W="$HOME/.claude"
    P="$HOME/.claude-personal"
    mkdir -p "$P"
    for n in backups cache file-history jobs paste-cache plans plugins projects \
             session-env session-index sessions shell-snapshots tasks telemetry \
             history.jsonl settings.json statusline-command.sh; do
      [ -e "$W/$n" ] || continue
      if [ -e "$P/$n" ] && [ ! -L "$P/$n" ]; then
        echo "claude-personal: $P/$n is real, not linking (move it aside first)" >&2
        continue
      fi
      ln -sfn "$W/$n" "$P/$n"
    done
    # One instruction set for both accounts lives in ~/AGENTS.md. A user-level
    # CLAUDE.md in either profile loads for that account only, so rules in it
    # silently skip the other one. Fold it into configs/claude/AGENTS.md.
    for f in "$W/CLAUDE.md" "$P/CLAUDE.md"; do
      [ -e "$f" ] && echo "claude: $f exists and loads for one profile only; move its rules into configs/claude/AGENTS.md" >&2
    done
    true
  '';
}
