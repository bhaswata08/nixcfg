{
  pkgs, config,
  ...
}:
{
  hardware.graphics.enable = true;
  hardware.sane = {
    enable = true;
    extraBackends = [ pkgs.sane-airscan ];
  };
  virtualisation.docker.enable = true;
  virtualisation.waydroid.enable = true;
  zramSwap.enable = true;
  hardware.bluetooth.enable = true;

  # On 2026-09-30 a switch that compiled C++ from source used up all RAM and
  # zram, and the machine locked up. The defaults (max-jobs = 24, cores = 0)
  # allow 24 builds with 24 compiler threads each. Cap the total at about 24.
  nix.settings = {
    max-jobs = 4;
    cores = 6;
  };

  # zram swap stops the kernel OOM killer from firing, so cap the daemon
  # instead. A runaway build is throttled, then killed inside its own cgroup,
  # and the desktop keeps running.
  systemd.services.nix-daemon.serviceConfig = {
    MemoryHigh = "20G";
    MemoryMax = "24G";
    ManagedOOMMemoryPressure = "kill";
    ManagedOOMMemoryPressureLimit = "80%";
  };
  systemd.oomd = {
    enableRootSlice = true;
    enableUserSlices = true;
  };

  # On 2026-12-02 the desktop thrashed for 5 minutes with zram near full and
  # needed a hard reset. oomd killed nothing, because its limits only cover
  # nix-daemon. earlyoom watches free RAM and free swap instead of pressure.
  # It sends SIGTERM when both are below 10%, and SIGKILL below 5%. Browser
  # tabs and compilers go first. The compositor, the shell bar and the
  # terminals are protected.
  services.earlyoom = {
    enable = true;
    freeMemThreshold = 10;
    freeSwapThreshold = 10;
    enableNotifications = true;
    extraArgs = [
      "--prefer"
      "^(Isolated Web Co|Web Content|cc1plus|rustc|ld|node)$"
      "--avoid"
      "^(niri|noctalia|wezterm|herdr|Xwayland|pipewire|wireplumber|systemd|nix-daemon)$"
    ];
  };

  # kdump. On a panic, the kernel kexecs into a second copy of itself in the
  # reserved memory and stops at a rescue shell. Save the dump from there with
  # `cp /proc/vmcore /var/crash-$(date +%F).vmcore`, then reboot. This also
  # sets nmi_watchdog=panic and softlockup_panic=1, so hard lockups panic and
  # get a dump. It does not catch swap thrashing, which earlyoom covers.
  # 128M (the default) is too small for this initrd.
  boot.crashDump = {
    enable = true;
    reservedMemory = "512M";
  };
}
