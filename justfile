switch:
    nh os switch .

boot:
    nh os boot .

test:
    nh os test .

update:
    NIX_CONFIG="access-tokens = github.com=$(gh auth token)" nix flake update
    git add flake.lock
    git diff --cached --quiet flake.lock || { git commit -m "global(flake.lock): update flake lock" flake.lock && git push; }

# Safe to rerun; both installers replace an existing copy.
# Reinstall what nix does not own: herdr plugins and installer-owned Claude skills
restore: restore-herdr-plugins restore-skills

restore-herdr-plugins:
    herdr plugin install thanhdat77/herdr-navigator --ref v0.3.5 -y
    herdr plugin install rmarganti/herdr-pluck --ref 29e12ea85d1ed948d329d4e0884d79c6fa938144 -y

restore-skills:
    jq -r '.skills | to_entries[] | "\(.value.source) \(.key)"' configs/claude/skill-sources.json \
      | while read -r src name; do npx -y skills add "$src" --skill "$name" -g -y; done
