#![allow(
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]

pub mod apply;
pub mod nar;
pub mod narinfo;
pub mod nixbase32;
pub mod path;
pub mod prebuilt;
pub mod profile;
pub mod store;

pub const NIX_STORE: &str = "/nix/store";
pub const DEFAULT_CACHE: &str = "https://cache.nixos.org";
pub const DEFAULT_KEY: &str = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";
