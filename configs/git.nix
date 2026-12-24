_: {
  # Writes ~/.config/git/config and ~/.config/git/ignore. A hand-made
  # ~/.gitconfig would still load on top of these, so keep that file absent.
  programs.git = {
    enable = true;
    lfs.enable = true;
    ignores = [ "**/.claude/settings.local.json" ];
    settings = {
      user = {
        name = "bhaswata";
        email = "bhaswata08@gmail.com";
      };
      # GitHub and gists authenticate through `gh`. The empty first entry
      # clears any helper inherited from a broader scope, so `store` below
      # never answers for them.
      credential."https://github.com".helper = [
        ""
        "!gh auth git-credential"
      ];
      credential."https://gist.github.com".helper = [
        ""
        "!gh auth git-credential"
      ];
      # Every other host (huggingface.co, the 10.180.52.60 server) still uses
      # the plaintext ~/.git-credentials store. It is kept because those
      # tokens live nowhere else.
      credential.helper = "store";
    };
  };
}
