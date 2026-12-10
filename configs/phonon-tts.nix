{
  pkgs,
  ...
}:

let
  projectDir = "/home/bhaswata/self_projects/phonon_server";
in
{
  # Local text-to-speech on 127.0.0.1:8880: Phonon 31M (gradium/phonon-31m-en)
  # with the Hadley voice, behind the slice of the kokoro-fastapi API that this
  # machine uses. Two clients: tts.nvim's openai backend
  # (configs/nvim/lua/plugins/tts.lua) and the zen addon adapter
  # (configs/kokoro-server.nix), which both used to talk to a kokoro-fastapi
  # container on this port.
  #
  # Phonon replaced Kokoro on 2026-12-08 after a blind test on technical text at
  # 1.6x: it tied for the best rating, starts speaking in 0.4-1.2 s against
  # Kokoro's 0.9-2.6 s, and runs about 12x realtime at 1.6x on this CPU, against
  # Kokoro's 4.4x. The benchmark is in ~/self_projects/tts_bench.
  #
  # Phonon has no speed control, so server.py applies ffmpeg atempo as a
  # streaming filter. Every requested voice maps to Hadley, so clients that
  # still send Kokoro voice names keep working.
  #
  # A user service for the same reason as kokoro-server: the project and its uv
  # venv live under /home/bhaswata, so Nix owns the unit and uv owns what runs
  # inside it. ptts is an abi3 wheel linked only against glibc, which nix-ld
  # (modules/nix-ld.nix) already serves.
  systemd.user.services.phonon-tts = {
    Unit = {
      Description = "Phonon TTS on the kokoro-fastapi API (127.0.0.1:8880)";
      Documentation = "file://${projectDir}/server.py";
      After = [ "network.target" ];
    };

    Service = {
      Type = "simple";
      WorkingDirectory = projectDir;
      Environment = [
        # The model and voice load from the shared HF cache. Offline mode keeps
        # startup off the network entirely, and a stale token in ~/.cache
        # cannot break it: HF rejects expired tokens even for public repos.
        "HF_HUB_OFFLINE=1"
        "FFMPEG=${pkgs.ffmpeg}/bin/ffmpeg"
      ];
      # --frozen pins the run to uv.lock, as in kokoro-server.nix.
      ExecStart = "${pkgs.uv}/bin/uv run --frozen python server.py";
      # Loading the model takes well under a second, so restarts are cheap.
      Restart = "on-failure";
      RestartSec = 5;
    };

    Install.WantedBy = [ "default.target" ];
  };
}
