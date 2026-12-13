{
  inputs = {
    optstore.url = "path:..";
    nixpkgs.follows = "optstore/nixpkgs";
    nix-darwin = {
      url = "github:nix-darwin/nix-darwin";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      optstore,
      nix-darwin,
      home-manager,
      ...
    }:
    {
      darwinConfigurations.example = nix-darwin.lib.darwinSystem {
        modules = [
          optstore.darwinModules.default
          home-manager.darwinModules.home-manager
          (
            { config, pkgs, ... }:
            let
              user = config.system.primaryUser;
            in
            {
              nixpkgs.hostPlatform = "aarch64-darwin";
              nix.enable = false;
              system.stateVersion = 6;
              system.primaryUser =
                let
                  u = builtins.getEnv "USER";
                in
                if u == "" then "example" else u;
              users.users.${user}.home = "/Users/${user}";

              environment.systemPackages = [
                pkgs.ripgrep
                (pkgs.stdenvNoCC.mkDerivation (finalAttrs: {
                  pname = "fzf-bin";
                  version = "0.75.0";
                  src = pkgs.fetchurl {
                    url = "https://github.com/junegunn/fzf/releases/download/v${finalAttrs.version}/fzf-${finalAttrs.version}-darwin_arm64.tar.gz";
                    hash = "sha256-HnZpjrSBQ25CEZvqaqbivZVS/wkHiddpwobjw6Tg3tY=";
                  };
                  sourceRoot = ".";
                  installPhase = "install -Dm755 fzf $out/bin/fzf";
                  passthru.optstore = {
                    url = builtins.head finalAttrs.src.urls;
                    hash = finalAttrs.src.outputHash;
                    files."bin/fzf" = "fzf";
                  };
                }))
              ];
              fonts.packages = [ pkgs.nerd-fonts.jetbrains-mono ];
              system.defaults.NSGlobalDomain.AppleInterfaceStyle = "Dark";
              launchd.user.agents.optstore-test.serviceConfig = {
                ProgramArguments = [ "${pkgs.hello}/bin/hello" ];
                RunAtLoad = true;
              };
              homebrew = {
                enable = true;
                brews = [ "hello" ];
              };

              home-manager.users.${user} = {
                home.stateVersion = "25.05";
                programs.zsh.enable = true;
                programs.git = {
                  enable = true;
                  settings.user.email = "example@example.com";
                };
                programs.starship = {
                  enable = true;
                  settings.add_newline = false;
                };
                programs.lazygit = {
                  enable = true;
                  settings.gui.showIcons = true;
                };
                programs.fastfetch = {
                  enable = true;
                  settings.logo.type = "none";
                };
                launchd.agents.optstore-hm-test = {
                  enable = true;
                  config = {
                    ProgramArguments = [ "${pkgs.hello}/bin/hello" ];
                    RunAtLoad = true;
                  };
                };
              };
            }
          )
        ];
      };
    };
}
