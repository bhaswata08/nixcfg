{
  pkgs, ...
}:
{
  # anyrun-daemon and kidex lived here. Both went with anyrun: rofi covers the
  # launcher and runner (configs/rofi.nix), and kidex had been crash-looping
  # out of its restart limit, so its index was never there to search.

  # The kokoro-fastapi container that served text-to-speech on 127.0.0.1:8880
  # lived here. Phonon replaced it on 2026-12-08 as a home-manager user
  # service on the same port and API: configs/phonon-tts.nix.

  systemd.services.flatpak-repo = {
    wantedBy = [ "multi-user.target" ];
    path = [ pkgs.flatpak ];
    script = ''
      flatpak remote-add --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
    '';
  };
}
