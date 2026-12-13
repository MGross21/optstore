<h1 align="center">optstore</h1>

<p align="center">
  <a href="https://github.com/MGross21/optstore/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/MGross21/optstore/ci.yml?branch=main&label=ci&color=7ebae4" alt="CI"></a>
  <img src="https://img.shields.io/github/v/tag/MGross21/optstore?label=version&color=7ebae4" alt="Version">
  <img src="https://img.shields.io/github/license/MGross21/optstore?color=7ebae4" alt="License">
</p>

Run a nix-darwin and home-manager configuration on macOS without `/nix`, a daemon or a mounted volume.

Packages come from binary caches, verified, relocated to `/opt/store` and re-signed. Nothing is built on the Mac.

## Quick start

```nix
inputs.optstore.url = "github:MGross21/optstore";
# modules = [ inputs.optstore.darwinModules.default ];
```

```sh
sudo mkdir -p /opt/store /usr/local/bin && sudo chown "$USER" /opt/store
curl -fsSL https://github.com/MGross21/optstore/releases/latest/download/optstore-aarch64-darwin.tar.gz | sudo tar xz -C /usr/local/bin
optstore bootstrap
optstore eval ~/dotfiles#HOST | optstore apply -
```
