{ ... }:

let
  # data/sdkjs-plugins, not the sdkjs-plugins beside data/: that one is left
  # over from an older Desktop Editors and 10.0 no longer reads it.
  pluginDir = ".local/share/onlyoffice/desktopeditors/data/sdkjs-plugins";
in
{
  # "Read aloud" plugin for ONLYOFFICE Desktop Editors: reads the selected text
  # with the local Phonon TTS server on 127.0.0.1:8880 (configs/phonon-tts.nix),
  # which answers CORS preflights for it.
  #
  # Desktop Editors load user plugins from this directory, each in a folder
  # named after its guid, and keep the plugin SDK (v1/, pluginBase.js) beside
  # them, which index.html reaches as ../v1. recursive links each file rather
  # than the folder, so the editor still owns the folder itself.
  home.file."${pluginDir}/{308C196E-8061-4E4D-914C-2F23BC8D7207}" = {
    source = ./onlyoffice/read-aloud;
    recursive = true;
  };
}
