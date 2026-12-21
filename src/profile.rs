use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::path::StorePath;
use crate::store::Store;

#[derive(Default)]
pub struct Conflicts {
    pub total: u64,
    /// `bin/` entries shadowed by an earlier root.
    pub bin: Vec<String>,
}

pub struct Generation {
    pub number: u32,
    pub conflicts: Conflicts,
    /// The current generation already had these roots and manifest.
    pub reused: bool,
}

impl Generation {
    pub fn report(&self, packages: usize) {
        if self.reused {
            eprintln!("generation {}: unchanged", self.number);
            return;
        }
        eprintln!(
            "generation {}: {packages} packages, {} conflicting files (first wins)",
            self.number, self.conflicts.total
        );
        if !self.conflicts.bin.is_empty() {
            eprintln!("shadowed commands: {}", self.conflicts.bin.join(" "));
        }
    }
}

pub struct Profiles {
    dir: PathBuf,
}

impl Profiles {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir.join("gens"))?;
        Ok(Self {
            dir: dir.to_owned(),
        })
    }

    fn generations(&self) -> Result<Vec<u32>> {
        let mut gens: Vec<u32> = fs::read_dir(self.dir.join("gens"))?
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .collect();
        gens.sort_unstable();
        Ok(gens)
    }

    pub fn current_dir(&self) -> PathBuf {
        self.dir.join("current")
    }

    pub fn current(&self) -> Option<u32> {
        fs::read_link(self.dir.join("current"))
            .ok()?
            .file_name()?
            .to_str()?
            .parse()
            .ok()
    }

    fn roots_file(&self, n: u32) -> PathBuf {
        self.dir.join("gens").join(format!("{n}.roots"))
    }

    fn manifest_file(&self, n: u32) -> PathBuf {
        self.dir.join("gens").join(format!("{n}.json"))
    }

    /// Manifest a generation was applied from, if recorded.
    pub fn manifest(&self, n: u32) -> Option<String> {
        fs::read_to_string(self.manifest_file(n)).ok()
    }

    pub fn activate(&self, n: u32) -> Result<()> {
        ensure!(self.generations()?.contains(&n), "no generation {n}");
        self.set_current(n)
    }

    fn set_current(&self, n: u32) -> Result<()> {
        let tmp = self.dir.join(".current-tmp");
        let _ = fs::remove_file(&tmp);
        symlink(format!("gens/{n}"), &tmp)?;
        fs::rename(&tmp, self.dir.join("current"))?;
        Ok(())
    }

    /// New generation merging `roots`; `also_live` stays reachable for gc without being linked.
    pub fn switch_with(
        &self,
        store: &Store,
        roots: &[StorePath],
        also_live: &[StorePath],
        manifest: &str,
    ) -> Result<Generation> {
        let live: Vec<&str> = roots
            .iter()
            .chain(also_live)
            .map(StorePath::as_str)
            .collect();
        let live = live.join("\n");
        if let Some(cur) = self.current()
            && fs::read_to_string(self.roots_file(cur)).is_ok_and(|r| r == live)
            && self.manifest(cur).is_some_and(|m| m == manifest)
        {
            return Ok(Generation {
                number: cur,
                conflicts: Conflicts::default(),
                reused: true,
            });
        }
        let number = self.generations()?.last().map_or(1, |g| g + 1);
        let gen_dir = self.dir.join("gens").join(number.to_string());
        fs::create_dir(&gen_dir)?;
        let mut conflicts = Conflicts::default();
        for r in roots {
            let src = store.path(r);
            if fs::metadata(&src)?.is_dir() {
                link_into(&src, &gen_dir, Path::new(""), &mut conflicts)
                    .with_context(|| format!("linking {r}"))?;
            }
        }
        fs::write(self.roots_file(number), live)?;
        fs::write(self.manifest_file(number), manifest)?;
        self.set_current(number)?;
        Ok(Generation {
            number,
            conflicts,
            reused: false,
        })
    }

    pub fn previous(&self) -> Result<u32> {
        let cur = self.current().context("no current generation")?;
        let Some(prev) = self.generations()?.into_iter().rfind(|&g| g < cur) else {
            bail!("no generation before {cur}");
        };
        Ok(prev)
    }

    /// Drops all but the newest `keep` generations (and the current one); returns roots still live.
    pub fn prune(&self, keep: usize) -> Result<Vec<StorePath>> {
        let cur = self.current();
        let gens = self.generations()?;
        let cutoff = gens.len().saturating_sub(keep);
        let mut live = Vec::new();
        for (i, g) in gens.into_iter().enumerate() {
            if i < cutoff && Some(g) != cur {
                remove_links(&self.dir.join("gens").join(g.to_string()))?;
                fs::remove_file(self.roots_file(g))?;
                let _ = fs::remove_file(self.manifest_file(g));
            } else {
                for line in fs::read_to_string(self.roots_file(g))?.lines() {
                    live.push(StorePath::parse(line)?);
                }
            }
        }
        Ok(live)
    }
}

fn is_dir(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_dir())
}

fn link_into(src: &Path, dst: &Path, rel: &Path, conflicts: &mut Conflicts) -> io::Result<()> {
    for e in fs::read_dir(src)? {
        let s = e?.path();
        let name = s.file_name().unwrap_or_default();
        let d = dst.join(name);
        let r = rel.join(name);
        match fs::symlink_metadata(&d) {
            Err(_) => symlink(&s, &d)?,
            Ok(m) if m.file_type().is_symlink() && is_dir(&d) && is_dir(&s) => {
                let prev = fs::read_link(&d)?;
                fs::remove_file(&d)?;
                fs::create_dir(&d)?;
                link_into(&prev, &d, &r, conflicts)?;
                link_into(&s, &d, &r, conflicts)?;
            }
            Ok(m) if m.is_dir() && is_dir(&s) => link_into(&s, &d, &r, conflicts)?,
            Ok(_) => {
                conflicts.total += 1;
                if rel == Path::new("bin") {
                    conflicts.bin.push(name.to_string_lossy().into_owned());
                }
            }
        }
    }
    Ok(())
}

fn remove_links(dir: &Path) -> io::Result<()> {
    for e in fs::read_dir(dir)? {
        let p = e?.path();
        if fs::symlink_metadata(&p)?.is_dir() {
            remove_links(&p)?;
        } else {
            fs::remove_file(&p)?;
        }
    }
    fs::remove_dir(dir)
}
