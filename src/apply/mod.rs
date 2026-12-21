mod home;
mod macos;
mod manifest;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

pub use manifest::{HomePath, Manifest};

use crate::path::{StorePath, scan_refs};
use crate::profile::Profiles;
use crate::store::{Fetcher, Store};

pub enum Mode {
    /// Make a new generation, or keep the current one if nothing changed.
    Switch,
    /// Report what `Switch` would change.
    DryRun,
    /// Re-activate an existing generation from its recorded manifest.
    Reactivate(u32),
}

pub struct Options {
    pub home: PathBuf,
    pub brew: bool,
    pub macos: bool,
    pub mode: Mode,
}

impl Options {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            brew: true,
            macos: cfg!(target_os = "macos"),
            mode: Mode::Switch,
        }
    }
}

/// One application of a manifest.
struct Session<'a> {
    store: &'a Store,
    profiles: &'a Profiles,
    state: &'a Path,
    m: &'a Manifest,
    opts: &'a Options,
    profile: String,
}

impl Session<'_> {
    /// Maps `/nix/store` to the store and `@profile@` to the current profile.
    fn render(&self, s: &str) -> String {
        self.store.rewrite(s).replace("@profile@", &self.profile)
    }
}

/// Store paths a manifest needs, by origin.
struct Wanted {
    /// Written or downloaded here rather than fetched from a cache.
    local: BTreeSet<StorePath>,
    packages: Vec<StorePath>,
    fonts: Vec<StorePath>,
    /// Referenced from config text.
    referenced: BTreeSet<StorePath>,
}

impl Wanted {
    fn new(store: &Store, m: &Manifest) -> Result<Self> {
        let parse = |ps: &[String]| -> Result<Vec<StorePath>> {
            ps.iter().map(|p| store.parse(p)).collect()
        };
        let local: BTreeSet<StorePath> = m
            .generated
            .iter()
            .map(|g| &g.path)
            .chain(m.prebuilt.iter().map(|b| &b.path))
            .map(|p| store.parse(p))
            .collect::<Result<_>>()?;
        let referenced = m
            .texts()
            .flat_map(scan_refs)
            .filter(|p| !local.contains(p))
            .collect();
        Ok(Self {
            packages: parse(&m.packages)?,
            fonts: parse(&m.fonts)?,
            local,
            referenced,
        })
    }

    /// Roots to fetch from caches.
    fn remote(&self) -> Vec<StorePath> {
        self.packages
            .iter()
            .chain(&self.referenced)
            .chain(&self.fonts)
            .filter(|p| !self.local.contains(*p))
            .cloned()
            .collect()
    }
}

pub fn apply(
    fetcher: &mut Fetcher,
    profiles: &Profiles,
    state: &Path,
    m: &Manifest,
    opts: &Options,
) -> Result<()> {
    let store = fetcher.store;
    let s = Session {
        store,
        profiles,
        state,
        m,
        opts,
        profile: profiles.current_dir().to_string_lossy().into_owned(),
    };
    for u in &m.unresolved {
        eprintln!("unresolved file (not managed): {u}");
    }
    for u in &m.unsupported {
        eprintln!("not applied: {u}");
    }
    let wanted = Wanted::new(store, m)?;
    match opts.mode {
        Mode::DryRun => s.dry_run(fetcher, &wanted),
        Mode::Switch | Mode::Reactivate(_) => s.switch(fetcher, &wanted),
    }
}

impl Session<'_> {
    fn dry_run(&self, fetcher: &Fetcher, w: &Wanted) -> Result<()> {
        let new_local = w.local.iter().filter(|p| !self.store.present(p)).count();
        let mut roots = w.remote();
        for g in &self.m.generated {
            roots.extend(
                scan_refs(&g.text)
                    .into_iter()
                    .filter(|p| !w.local.contains(p)),
            );
        }
        let plan = fetcher.plan(&roots)?;
        eprintln!(
            "would fetch {} paths ({} MiB unpacked) and make {new_local} locally",
            plan.paths,
            plan.nar_bytes >> 20
        );
        let f = self.apply_files(&self.hooked_files(), true)?;
        eprintln!(
            "home: would write {}, back up {}, remove {}; {} unchanged",
            f.written, f.backed_up, f.removed, f.unchanged
        );
        if self.opts.macos {
            eprintln!("agents: would (re)load {}", self.apply_agents(true)?);
            if !self.m.defaults.user.trim().is_empty() {
                eprintln!("would run user defaults");
            }
        }
        if self.opts.brew && !self.m.brewfile.trim().is_empty() {
            eprintln!("would run brew bundle");
        }
        Ok(())
    }

    fn switch(&self, fetcher: &mut Fetcher, w: &Wanted) -> Result<()> {
        let store = self.store;
        let mut made = 0;
        for g in &self.m.generated {
            let p = store.parse(&g.path)?;
            let rendered = self.render(&g.text);
            made += usize::from(store.put_generated(
                &p,
                &g.destination,
                &g.text,
                &rendered,
                g.executable,
            )?);
        }
        for b in &self.m.prebuilt {
            made += usize::from(b.install(fetcher).with_context(|| b.url.clone())?);
        }
        if made > 0 {
            eprintln!("{made} store paths made locally");
        }
        let mut roots = w.remote();
        for p in &w.local {
            roots.extend(store.refs(p)?);
        }
        let present: BTreeSet<StorePath> = fetcher.fetch(&roots, true)?.into_iter().collect();
        for p in w.referenced.iter().filter(|p| !present.contains(*p)) {
            eprintln!("warning: config references uncached path {p}");
        }

        let packages: Vec<StorePath> = w
            .packages
            .iter()
            .filter(|p| present.contains(*p) || w.local.contains(*p))
            .cloned()
            .collect();
        if let Mode::Reactivate(n) = self.opts.mode {
            self.profiles.activate(n)?;
            eprintln!("generation {n}");
        } else {
            let live: Vec<StorePath> = present.iter().chain(&w.local).cloned().collect();
            self.profiles
                .switch_with(store, &packages, &live, &self.m.raw)?
                .report(packages.len());
        }

        self.write_etc()?;
        let f = self.apply_files(&self.hooked_files(), false)?;
        eprintln!(
            "home: {} written, {} unchanged, {} backed up, {} removed",
            f.written, f.unchanged, f.backed_up, f.removed
        );
        if self.opts.macos {
            self.apply_macos(&w.fonts, &present)?;
        }
        self.brew()
    }

    fn apply_macos(&self, fonts: &[StorePath], present: &BTreeSet<StorePath>) -> Result<()> {
        let sources: Vec<PathBuf> = std::iter::once(self.profiles.current_dir())
            .chain(
                fonts
                    .iter()
                    .filter(|f| present.contains(*f))
                    .map(|f| self.store.path(f)),
            )
            .map(|p| p.join("share/fonts"))
            .collect();
        let f = macos::sync_fonts(&sources, &macos::fonts_dir(&self.opts.home))?;
        eprintln!(
            "fonts: {} installed, {} unchanged, {} removed",
            f.copied, f.unchanged, f.removed
        );
        self.apply_agents(false)?;
        let defaults = &self.m.defaults;
        if !defaults.user.trim().is_empty() {
            run(
                "defaults",
                Command::new("/bin/bash")
                    .arg("-c")
                    .arg(self.render(&defaults.user)),
            );
        }
        if !defaults.system.trim().is_empty() {
            let path = self.state.join("system-defaults.sh");
            fs::write(&path, self.render(&defaults.system))?;
            eprintln!("system defaults need root: sudo bash {}", path.display());
        }
        Ok(())
    }

    fn brew(&self) -> Result<()> {
        if self.m.brewfile.trim().is_empty() {
            return Ok(());
        }
        let path = self.state.join("Brewfile");
        fs::write(&path, &self.m.brewfile)?;
        if self.opts.brew {
            run(
                "brew bundle",
                Command::new("brew")
                    .args(["bundle", "--no-upgrade", "--file"])
                    .arg(&path),
            );
        } else {
            eprintln!("brew: skipped; run brew bundle --file {}", path.display());
        }
        Ok(())
    }
}

fn run(what: &str, cmd: &mut Command) {
    match cmd.status() {
        Ok(s) if s.success() => eprintln!("{what}: ok"),
        Ok(s) => eprintln!("warning: {what} exited with {s}"),
        Err(e) => eprintln!("warning: {what} failed to start: {e}"),
    }
}

/// Removes everything optstore put in `home` and `state`, restoring backed-up files.
pub fn uninstall(state: &Path, home: &Path, macos: bool) -> Result<()> {
    if macos {
        macos::remove(state, home)?;
    }
    let (mut removed, mut restored) = (0, 0);
    for rel in home::read_list(&state.join("home-files")) {
        let p = home.join(&rel);
        removed += usize::from(home::remove_any(&p)?);
        let bak = home::backup_path(&p);
        if fs::symlink_metadata(&bak).is_ok() {
            fs::rename(&bak, &p)?;
            restored += 1;
        } else {
            home::prune_empty_parents(&p, home);
        }
    }
    eprintln!("home: {removed} removed, {restored} restored from backup");
    home::remove_any(state)?;
    Ok(())
}
