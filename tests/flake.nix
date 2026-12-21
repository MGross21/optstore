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
              system = {
                stateVersion = 6;
                primaryUser =
                  let
                    u = builtins.getEnv "USER";
                  in
                  if u == "" then "example" else u;
                defaults.NSGlobalDomain.AppleInterfaceStyle = "Dark";
              };
              users.users.${user}.home = "/Users/${user}";

              environment = {
                systemPackages = [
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
                variables.OPTSTORE_EXAMPLE =
                  let
                    v = builtins.getEnv "OPTSTORE_EXAMPLE";
                  in
                  if v == "" then "1" else v;
              };
              fonts.packages = [ pkgs.nerd-fonts.jetbrains-mono ];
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
                xdg.configFile.example.source = ./config;
                programs = {
                  zsh.enable = true;
                  git = {
                    enable = true;
                    settings.user.email = "example@example.com";
                  };
                  starship = {
                    enable = true;
                    settings.add_newline = false;
                  };
                  lazygit = {
                    enable = true;
                    settings.gui.showIcons = true;
                  };
                  fastfetch = {
                    enable = true;
                    settings.logo.type = "none";
                  };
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
