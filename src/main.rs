use std::env;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use optstore::narinfo::TrustedKey;
use optstore::path::StorePath;
use optstore::profile::Profiles;
use optstore::store::{Fetcher, Store};
use optstore::{DEFAULT_CACHE, DEFAULT_KEY, apply};

const NIX_VERSION: &str = "2.35.6";

/// Install Nix-built environments without /nix: relocate binary-cache closures into a same-length store.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Store directory; must be exactly as long as /nix/store.
    #[arg(
        long,
        env = "OPTSTORE_STORE",
        default_value = "/opt/store",
        global = true
    )]
    store: String,
    /// State directory for profiles and bookkeeping [default: ~/.local/state/optstore].
    #[arg(long, env = "OPTSTORE_STATE", global = true)]
    state: Option<PathBuf>,
    /// Binary caches; overrides the manifest.
    #[arg(
        long = "cache",
        env = "OPTSTORE_CACHES",
        value_delimiter = ' ',
        global = true
    )]
    caches: Vec<String>,
    /// Trusted signing keys; overrides the manifest.
    #[arg(
        long = "key",
        env = "OPTSTORE_KEYS",
        value_delimiter = ' ',
        global = true
    )]
    keys: Vec<String>,
    /// Parallel downloads.
    #[arg(long, env = "OPTSTORE_JOBS", default_value_t = 16, global = true)]
    jobs: usize,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Fetch a relocated Nix evaluator into the state directory.
    Bootstrap {
        #[arg(default_value = NIX_VERSION)]
        version: String,
    },
    /// Print darwinConfigurations.HOST.config.optstore.manifest as JSON.
    Eval {
        /// FLAKE#HOST
        target: String,
        /// Extra arguments for nix eval, after --.
        #[arg(last = true)]
        nix_args: Vec<String>,
    },
    /// Switch to a manifest: packages, home files, agents, defaults, fonts, Homebrew.
    Apply {
        /// Write the Brewfile without running brew bundle.
        #[arg(long)]
        no_brew: bool,
        /// Home directory to manage [default: $HOME].
        #[arg(long, env = "OPTSTORE_HOME")]
        home: Option<PathBuf>,
        /// Manifest JSON file, or - for stdin.
        manifest: PathBuf,
    },
    /// Point the profile at the previous generation.
    Rollback,
    /// Drop old generations and delete unreachable store paths.
    Gc {
        /// Generations to keep.
        #[arg(long, default_value_t = 3)]
        keep: usize,
    },
}

struct Ctx {
    caches: Vec<String>,
    keys: Vec<String>,
    jobs: usize,
}

impl Ctx {
    fn fetcher<'a>(
        &self,
        store: &'a Store,
        caches: &[String],
        keys: &[String],
    ) -> Result<Fetcher<'a>> {
        let pick = |cli: &[String], fallback: &[String]| -> Vec<String> {
            if cli.is_empty() { fallback } else { cli }.to_vec()
        };
        let keys = pick(&self.keys, keys)
            .iter()
            .map(|k| TrustedKey::parse(k))
            .collect::<Result<_>>()?;
        Fetcher::new(store, pick(&self.caches, caches), keys, self.jobs)
    }

    fn default_fetcher<'a>(&self, store: &'a Store) -> Result<Fetcher<'a>> {
        self.fetcher(
            store,
            &[DEFAULT_CACHE.to_owned()],
            &[DEFAULT_KEY.to_owned()],
        )
    }
}

fn home() -> Result<PathBuf> {
    env::var_os("HOME").map(PathBuf::from).context("HOME unset")
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let state = match cli.state {
        Some(s) => s,
        None => home()?.join(".local/state/optstore"),
    };
    let ctx = Ctx {
        caches: cli.caches,
        keys: cli.keys,
        jobs: cli.jobs,
    };
    let open = || Store::open(&cli.store);

    match cli.cmd {
        Cmd::Eval { target, nix_args } => eval(&state, &target, &nix_args)?,
        Cmd::Bootstrap { version } => {
            let store = open()?;
            let nix = bootstrap(&mut ctx.default_fetcher(&store)?, &state, &version)?;
            println!("{}", nix.display());
        }
        Cmd::Apply {
            no_brew,
            home: home_dir,
            manifest,
        } => {
            let store = open()?;
            let manifest = apply::Manifest::load(&manifest)?;
            let opts = apply::Options {
                home: match home_dir {
                    Some(h) => h,
                    None => home()?,
                },
                brew: !no_brew,
                macos: cfg!(target_os = "macos"),
            };
            let mut fetcher = ctx.fetcher(&store, &manifest.caches, &manifest.keys)?;
            let profiles = Profiles::open(&state)?;
            apply::apply(&mut fetcher, &profiles, &state, &manifest, &opts)?;
        }
        Cmd::Rollback => {
            let _lock = open()?;
            eprintln!("now at generation {}", Profiles::open(&state)?.rollback()?);
        }
        Cmd::Gc { keep } => {
            let store = open()?;
            let live = Profiles::open(&state)?.prune(keep)?;
            let (removed, kept) = store.gc(&live)?;
            eprintln!("gc: removed {removed} paths, kept {kept}");
        }
    }
    Ok(())
}

fn host_system() -> Result<&'static str> {
    Ok(match (env::consts::ARCH, env::consts::OS) {
        ("aarch64", "macos") => "aarch64-darwin",
        ("x86_64", "macos") => "x86_64-darwin",
        ("aarch64", "linux") => "aarch64-linux",
        ("x86_64", "linux") => "x86_64-linux",
        (a, o) => bail!("unsupported platform {a}-{o}"),
    })
}

fn bootstrap(fetcher: &mut Fetcher, state: &Path, version: &str) -> Result<PathBuf> {
    let url = format!("https://releases.nixos.org/nix/nix-{version}/fallback-paths.nix");
    let system = host_system()?;
    let path = fetcher
        .get_text(&url)?
        .lines()
        .find_map(|l| {
            let (k, v) = l.trim().split_once(" = ")?;
            (k == system).then(|| v.trim_end_matches(';').trim_matches('"').to_owned())
        })
        .with_context(|| format!("{url} has no {system} entry"))?;
    let p = StorePath::parse(&path)?;
    fetcher.fetch(std::slice::from_ref(&p), false)?;
    let link = state.join("nix");
    let tmp = state.join(".nix-tmp");
    fs::create_dir_all(state)?;
    let _ = fs::remove_file(&tmp);
    symlink(fetcher.store.path(&p), &tmp)?;
    fs::rename(&tmp, &link)?;
    Ok(link.join("bin/nix"))
}

fn eval(state: &Path, target: &str, extra: &[String]) -> Result<()> {
    let (flake, host) = target.rsplit_once('#').context("eval FLAKE#HOST")?;
    let nix = state.join("nix/bin/nix");
    if !nix.exists() {
        bail!("{} missing; run optstore bootstrap first", nix.display());
    }
    let mut cmd = Command::new(&nix);
    if env::var_os("NIX_SSL_CERT_FILE").is_none() && Path::new("/etc/ssl/cert.pem").exists() {
        cmd.env("NIX_SSL_CERT_FILE", "/etc/ssl/cert.pem");
    }
    let status = cmd
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--json",
        ])
        .args(["--store", "dummy://?read-only=false&store=/nix/store"])
        .args(["--option", "substituters", ""])
        .arg(format!(
            "{flake}#darwinConfigurations.{host}.config.optstore.manifest"
        ))
        .args(extra)
        .status()?;
    if !status.success() {
        bail!("nix eval failed: {status}");
    }
    Ok(())
}
