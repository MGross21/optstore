<h1 align="center">optstore</h1>

<p align="center">
  <a href="https://github.com/MGross21/optstore/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/MGross21/optstore/ci.yml?branch=main&label=ci&color=7ebae4" alt="CI"></a>
  <img src="https://img.shields.io/github/v/tag/MGross21/optstore?label=version&color=7ebae4" alt="Version">
  <img src="https://img.shields.io/github/license/MGross21/optstore?color=7ebae4" alt="License">
</p>

Run a nix-darwin and home-manager configuration on macOS without `/nix`, a daemon or a mounted volume.

Packages come from binary caches, verified, relocated to `/opt/store` and re-signed. Nothing is built on the Mac and nothing runs as root after install.

## Quick start

```nix
inputs.optstore.url = "github:MGross21/optstore";
# modules = [ inputs.optstore.darwinModules.default ];
```

```sh
curl -fsSLO https://github.com/MGross21/optstore/releases/latest/download/optstore.pkg
sudo installer -pkg optstore.pkg -target /
optstore apply --dry-run ~/dotfiles#HOST
optstore apply ~/dotfiles#HOST
```

`optstore --help` covers `rollback`, `gc` and `uninstall`.
