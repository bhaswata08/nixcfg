{
  pkgs,
  ...
}:
let
  # orjson 3.13 became a wrapper around meteorjson, which nixpkgs' anki does not
  # hand to its offline uv install. Fixed upstream in NixOS/nixpkgs#607184; drop
  # this once nixos-unstable has it.
  anki = pkgs.anki.overrideAttrs (old: {
    env = old.env // {
      UV_FIND_LINKS = "${old.env.UV_FIND_LINKS},${pkgs.python3.pkgs.meteorjson.dist}";
    };
  });
in
{
  environment.systemPackages = [
    anki
  ]
  ++ (with pkgs; [
    onlyoffice-desktopeditors
    libreoffice
    drawing
    obsidian
    thunderbird
  ]);

}
