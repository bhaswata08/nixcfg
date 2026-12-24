{
  pkgs, config,
  ...
}:
{
  hardware.graphics.enable = true;
  hardware.nvidia = {
    modesetting.enable = true;
    powerManagement.enable = true;
    powerManagement.finegrained = true;
    open = false; 
    nvidiaSettings = true;
    package = config.boot.kernelPackages.nvidiaPackages.stable;
  };
  hardware.nvidia.prime = {
    offload = {
      enable = true;
      enableOffloadCmd = true;
    };
    intelBusId = "PCI:0:2:0";
    nvidiaBusId = "PCI:1:0:0";
  };
  hardware.nvidia-container-toolkit.enable = true;
  hardware.sane = {
    enable = true;
    extraBackends = [ pkgs.sane-airscan ];
  };
  virtualisation.docker.enable = true;
  virtualisation.waydroid.enable = true;
  zramSwap.enable = true;
  hardware.bluetooth.enable = true;

  # zram swap stops the kernel OOM killer from firing, so cap the daemon. A
  # runaway build is throttled, then killed inside its own cgroup, and the
  # desktop keeps running. Sized for this laptop's 15 GiB of RAM; job and
  # thread counts are in modules/nix-builds.nix.
  systemd.services.nix-daemon.serviceConfig = {
    MemoryHigh = "9G";
    MemoryMax = "11G";
    ManagedOOMMemoryPressure = "kill";
    ManagedOOMMemoryPressureLimit = "80%";
  };
  systemd.oomd = {
    enableRootSlice = true;
    enableUserSlices = true;
  };

  # On 2026-12-02 the work PC thrashed for 5 minutes with zram near full and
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
}
