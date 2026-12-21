use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::Session;
use super::manifest::{FileEntry, HomePath};
use crate::nar::remove_tree;

const COPY_MARKER: &str = ".optstore-source";

#[derive(Default)]
pub struct FileStats {
    pub written: usize,
    pub unchanged: usize,
    pub backed_up: usize,
    pub removed: usize,
}

pub fn read_list(path: &Path) -> BTreeSet<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

pub fn write_list<'a>(path: &Path, items: impl IntoIterator<Item = &'a str>) -> Result<()> {
    fs::write(path, items.into_iter().collect::<Vec<_>>().join("\n"))?;
    Ok(())
}

pub fn backup_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".optstore-backup");
    s.into()
}

pub fn remove_any(p: &Path) -> Result<bool> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => remove_tree(p)?,
        Ok(_) => fs::remove_file(p)?,
        Err(_) => return Ok(false),
    }
    Ok(true)
}

/// Removes `p`'s parent directories up to `root` while they are empty.
pub fn prune_empty_parents(p: &Path, root: &Path) {
    for dir in p.ancestors().skip(1).take_while(|d| *d != root) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
    }
}

fn sh_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', r"'\''"))
}

impl Session<'_> {
    fn etc(&self) -> PathBuf {
        self.state.join("etc")
    }

    /// The manifest's files, with each managed rc file sourcing its emulated /etc counterpart.
    pub(super) fn hooked_files(&self) -> BTreeMap<HomePath, FileEntry> {
        let mut files = self.m.files.clone();
        let mut hooked = 0;
        for rc in self.m.shell.keys() {
            if let Some(FileEntry::Text { text, .. }) = files.get_mut(rc) {
                let etc = self.etc().join(rc.as_str().trim_start_matches('.'));
                *text = format!(". {}\n{text}", sh_quote(&etc));
                hooked += 1;
            }
        }
        if hooked == 0 && !self.m.shell.is_empty() {
            eprintln!(
                "shell: no managed rc file; add `. {}` to ~/.zshenv for PATH and environment",
                sh_quote(&self.etc().join("zshenv"))
            );
        }
        files
    }

    pub(super) fn write_etc(&self) -> Result<()> {
        let etc = self.etc();
        remove_any(&etc)?;
        if self.m.shell.is_empty() {
            return Ok(());
        }
        fs::create_dir_all(&etc)?;
        for (rc, text) in &self.m.shell {
            fs::write(
                etc.join(rc.as_str().trim_start_matches('.')),
                self.render(text),
            )?;
        }
        Ok(())
    }

    pub(super) fn apply_files(
        &self,
        files: &BTreeMap<HomePath, FileEntry>,
        dry_run: bool,
    ) -> Result<FileStats> {
        let list = self.state.join("home-files");
        let old = read_list(&list);
        let mut s = FileStats::default();

        for (rel, entry) in files {
            let dst = self.opts.home.join(rel);
            let rendered = self.render(entry.source());
            let managed = old.contains(rel.as_str());
            if managed && is_current(&dst, entry, &rendered) {
                s.unchanged += 1;
                continue;
            }
            if let Ok(meta) = fs::symlink_metadata(&dst) {
                if !managed {
                    let bak = backup_path(&dst);
                    ensure!(
                        fs::symlink_metadata(&bak).is_err(),
                        "{} exists; move it away",
                        bak.display()
                    );
                    if !dry_run {
                        fs::rename(&dst, &bak)?;
                    }
                    s.backed_up += 1;
                } else if meta.is_dir() && !matches!(entry, FileEntry::Copy { .. }) {
                    bail!("{} is a directory; refusing to replace it", dst.display());
                }
            }
            s.written += 1;
            if !dry_run {
                place(&dst, entry, &rendered)?;
            }
        }

        for rel in old
            .iter()
            .filter(|r| HomePath::try_from((*r).clone()).map_or(true, |r| !files.contains_key(&r)))
        {
            let p = self.opts.home.join(rel);
            if dry_run {
                s.removed += usize::from(fs::symlink_metadata(&p).is_ok());
            } else {
                s.removed += usize::from(remove_any(&p)?);
                prune_empty_parents(&p, &self.opts.home);
            }
        }
        if !dry_run {
            write_list(&list, files.keys().map(HomePath::as_str))?;
        }
        Ok(s)
    }
}

fn is_current(dst: &Path, entry: &FileEntry, rendered: &str) -> bool {
    match entry {
        FileEntry::Text { executable, .. } => fs::symlink_metadata(dst).is_ok_and(|m| {
            m.is_file()
                && (m.permissions().mode() & 0o111 != 0) == *executable
                && fs::read(dst).is_ok_and(|c| c == rendered.as_bytes())
        }),
        FileEntry::Symlink { .. } => fs::read_link(dst).is_ok_and(|t| t == Path::new(rendered)),
        FileEntry::Copy { .. } => {
            fs::read_to_string(dst.join(COPY_MARKER)).is_ok_and(|s| s == copy_key(rendered))
        }
    }
}

/// Builds `entry` next to `dst`, then renames it into place.
fn place(dst: &Path, entry: &FileEntry, rendered: &str) -> Result<()> {
    fs::create_dir_all(dst.parent().context("target parent")?)?;
    let mut name = std::ffi::OsString::from(".");
    name.push(dst.file_name().unwrap_or_default());
    name.push(".optstore-tmp");
    let tmp = dst.with_file_name(name);
    remove_any(&tmp)?;
    match entry {
        FileEntry::Text { executable, .. } => {
            fs::write(&tmp, rendered)?;
            let mode = if *executable { 0o755 } else { 0o644 };
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        }
        FileEntry::Symlink { .. } => symlink(rendered, &tmp)?,
        FileEntry::Copy { .. } => {
            fs::create_dir(&tmp)?;
            for src in resolved_entries(rendered) {
                copy_tree(&src, &tmp.join(src.file_name().unwrap_or_default()))?;
            }
            fs::write(tmp.join(COPY_MARKER), copy_key(rendered))?;
        }
    }
    if fs::symlink_metadata(dst).is_ok_and(|m| m.is_dir()) {
        remove_tree(dst)?;
    }
    fs::rename(&tmp, dst)?;
    Ok(())
}

fn resolved_entries(dir: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| fs::canonicalize(e.ok()?.path()).ok())
        .collect();
    out.sort();
    out
}

/// Identifies the resolved store contents of a copied directory.
fn copy_key(dir: &str) -> String {
    resolved_entries(dir)
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Recursive copy keeping symlinks; on APFS each file is a clone.
fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(src)?;
    if meta.is_dir() {
        fs::create_dir(dst)?;
        for e in fs::read_dir(src)? {
            let e = e?;
            copy_tree(&e.path(), &dst.join(e.file_name()))?;
        }
        fs::set_permissions(dst, fs::Permissions::from_mode(0o755))?;
    } else if meta.is_symlink() {
        symlink(fs::read_link(src)?, dst)?;
    } else {
        fs::copy(src, dst)?;
        let mode = if meta.permissions().mode() & 0o111 == 0 {
            0o644
        } else {
            0o755
        };
        fs::set_permissions(dst, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}
