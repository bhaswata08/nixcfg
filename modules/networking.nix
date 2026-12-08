{
  ...
}:
{
  networking.hostName = "frosties";
  networking.networkmanager.enable = true;
  networking.firewall.enable = true;
  # Open ports in the firewall. 9999 was open with nothing listening on it;
  # re-add a port here only while something actually serves on it.
  networking.firewall.allowedTCPPorts = [ ];
  # easy-dataset's compose bridge (network easy-dataset_default) reaching the ssh tunnels to
  # amd325x2: 28020 = DeepSeek-V4.1-Flash, 28040 = Qwen3-Embedding-4B. Bridge only, not the LAN.
  # The bridge name follows the network id, so recreating that network needs this updated.
  networking.firewall.interfaces."br-c4a84d77eea4".allowedTCPPorts = [ 28020 28040 ];
  networking.nftables.enable = true;
  # networking.firewall.allowedUDPPorts = [ ... ];
  networking.extraHosts = ''
    10.180.148.183 lumen.cdac.in
  '';
}
