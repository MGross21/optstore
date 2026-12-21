use std::env;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    /// Switch to a configuration: packages, home files, shell, agents, defaults, fonts, Homebrew.
    Apply {
        /// Show what would change without changing anything.
        #[arg(long, short = 'n')]
        dry_run: bool,
        /// Write the Brewfile without running brew bundle.
        #[arg(long)]
        no_brew: bool,
        /// Home directory to manage [default: $HOME].
        #[arg(long, env = "OPTSTORE_HOME")]
        home: Option<PathBuf>,
        /// FLAKE#HOST to evaluate, a manifest JSON file, or - for stdin.
        target: String,
        /// Extra arguments for nix eval, after --.
        #[arg(last = true)]
        nix_args: Vec<String>,
    },
    /// Re-activate the previous generation, including its files and agents.
    Rollback,
    /// Drop old generations and delete unreachable store paths.
    Gc {
        /// Generations to keep.
        #[arg(long, default_value_t = 3)]
        keep: usize,
    },
    /// Remove all managed files, agents, fonts, state and store contents.
    Uninstall,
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
        Cmd::Eval { target, nix_args } => {
            let store = open()?;
            print!("{}", eval(&ctx, &store, &state, &target, &nix_args)?);
        }
        Cmd::Bootstrap { version } => {
            let store = open()?;
            let nix = bootstrap(&mut ctx.default_fetcher(&store)?, &state, &version)?;
            println!("{}", nix.display());
        }
        Cmd::Apply {
            dry_run,
            no_brew,
            home: home_dir,
            target,
            nix_args,
        } => {
            let store = open()?;
            let manifest = if target == "-" || Path::new(&target).is_file() {
                apply::Manifest::load(Path::new(&target))?
            } else if target.contains('#') {
                apply::Manifest::parse(eval(&ctx, &store, &state, &target, &nix_args)?)?
            } else {
                bail!("{target}: not a manifest file or FLAKE#HOST");
            };
            let mut opts = apply::Options::new(match home_dir {
                Some(h) => h,
                None => home()?,
            });
            opts.brew = !no_brew;
            if dry_run {
                opts.mode = apply::Mode::DryRun;
            }
            let mut fetcher = ctx.fetcher(&store, &manifest.caches, &manifest.keys)?;
            apply::apply(
                &mut fetcher,
                &Profiles::open(&state)?,
                &state,
                &manifest,
                &opts,
            )?;
        }
        Cmd::Rollback => {
            let store = open()?;
            let profiles = Profiles::open(&state)?;
            let prev = profiles.previous()?;
            if let Some(raw) = profiles.manifest(prev) {
                let manifest = apply::Manifest::parse(raw)?;
                let mut opts = apply::Options::new(home()?);
                opts.mode = apply::Mode::Reactivate(prev);
                let mut fetcher = ctx.fetcher(&store, &manifest.caches, &manifest.keys)?;
                apply::apply(&mut fetcher, &profiles, &state, &manifest, &opts)?;
            } else {
                profiles.activate(prev)?;
                eprintln!("now at generation {prev}; it has no manifest, so only packages changed");
            }
        }
        Cmd::Gc { keep } => {
            let store = open()?;
            let mut live = Profiles::open(&state)?.prune(keep)?;
            if let Ok(nix) = fs::read_link(state.join("nix")) {
                live.push(store.parse(&nix.to_string_lossy())?);
            }
            let gc = store.gc(&live)?;
            eprintln!("gc: removed {} paths, kept {}", gc.removed, gc.kept);
        }
        Cmd::Uninstall => {
            apply::uninstall(&state, &home()?, cfg!(target_os = "macos"))?;
            let store = open()?;
            let removed = store.clear()?;
            eprintln!("store: {removed} paths removed");
            drop(store);
            eprintln!(
                "to remove the store directory itself: sudo rm -rf {}",
                cli.store
            );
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

/// CA bundle for Nix on macOS: the system roots plus those MDM installs in the System keychain.
fn ca_bundle(state: &Path) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let base = fs::read("/etc/ssl/cert.pem").ok()?;
    let mut pem = base;
    if let Ok(out) = Command::new("/usr/bin/security")
        .args([
            "find-certificate",
            "-a",
            "-p",
            "/Library/Keychains/System.keychain",
        ])
        .output()
        && out.status.success()
    {
        pem.extend_from_slice(&out.stdout);
    }
    let path = state.join("ca.pem");
    if fs::read(&path).ok().as_ref() != Some(&pem) {
        fs::create_dir_all(state).ok()?;
        fs::write(&path, &pem).ok()?;
    }
    Some(path)
}

/// Evaluates the manifest of `FLAKE#HOST`, bootstrapping Nix first if needed.
fn eval(ctx: &Ctx, store: &Store, state: &Path, target: &str, extra: &[String]) -> Result<String> {
    let (flake, host) = target.rsplit_once('#').context("expected FLAKE#HOST")?;
    let mut nix = state.join("nix/bin/nix");
    if !nix.exists() {
        nix = bootstrap(&mut ctx.default_fetcher(store)?, state, NIX_VERSION)?;
    }
    let mut cmd = Command::new(&nix);
    if env::var_os("NIX_SSL_CERT_FILE").is_none()
        && let Some(ca) = ca_bundle(state)
    {
        cmd.env("NIX_SSL_CERT_FILE", ca);
    }
    let out = cmd
        .args([
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--json",
        ])
        .args(["--store", "dummy://?read-only=false&store=/nix/store"])
        .args(["--option", "substituters", ""])
        .arg(format!(
            "{flake}#darwinConfigurations.\"{host}\".config.optstore.manifest"
        ))
        .args(extra)
        .stderr(Stdio::inherit())
        .output()?;
    if !out.status.success() {
        bail!("nix eval failed: {}", out.status);
    }
    Ok(String::from_utf8(out.stdout)?)
}
