use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Result;

use super::home::{read_list, write_list};
use super::{Session, run};

const FONT_EXTENSIONS: [&str; 3] = ["ttf", "otf", "ttc"];

pub fn fonts_dir(home: &Path) -> PathBuf {
    home.join("Library/Fonts/optstore")
}

fn agents_dir(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents")
}

#[derive(Default)]
pub struct FontStats {
    pub copied: usize,
    pub unchanged: usize,
    pub removed: usize,
}

/// Mirrors font files found under `sources` into `dst`.
pub fn sync_fonts(sources: &[PathBuf], dst: &Path) -> Result<FontStats> {
    let mut want: BTreeMap<OsString, PathBuf> = BTreeMap::new();
    let mut stack: Vec<PathBuf> = sources.iter().filter(|s| s.exists()).cloned().collect();
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir)? {
            let p = e?.path();
            if fs::metadata(&p)?.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| {
                FONT_EXTENSIONS.contains(&x.to_string_lossy().to_lowercase().as_str())
            }) && let Some(name) = p.file_name()
            {
                want.entry(name.to_owned()).or_insert(p);
            }
        }
    }
    fs::create_dir_all(dst)?;
    let mut s = FontStats::default();
    for e in fs::read_dir(dst)? {
        let e = e?;
        if !want.contains_key(&e.file_name()) {
            fs::remove_file(e.path())?;
            s.removed += 1;
        }
    }
    for (name, src) in &want {
        let out = dst.join(name);
        let same = match (fs::metadata(src), fs::metadata(&out)) {
            (Ok(a), Ok(b)) => a.len() == b.len() && fs::read(src)? == fs::read(&out)?,
            _ => false,
        };
        if same {
            s.unchanged += 1;
            continue;
        }
        let _ = fs::remove_file(&out);
        fs::copy(src, &out)?;
        fs::set_permissions(&out, fs::Permissions::from_mode(0o644))?;
        s.copied += 1;
    }
    Ok(s)
}

/// launchd domain of the current GUI user.
fn gui_domain() -> Result<String> {
    let uid = String::from_utf8(Command::new("/usr/bin/id").arg("-u").output()?.stdout)?;
    Ok(format!("gui/{}", uid.trim()))
}

fn label(plist: &str) -> &str {
    plist.trim_end_matches(".plist")
}

fn bootout(domain: &str, plist: &str) {
    let _ = Command::new("/bin/launchctl")
        .args(["bootout", &format!("{domain}/{}", label(plist))])
        .output();
}

impl Session<'_> {
    /// Loads new or changed agents and unloads removed ones; returns how many that is.
    pub(super) fn apply_agents(&self, dry_run: bool) -> Result<usize> {
        let dir = agents_dir(&self.opts.home);
        let list = self.state.join("launch-agents");
        let agents = &self.m.launch_agents;
        let old = read_list(&list);
        let gone: Vec<&String> = old.iter().filter(|n| !agents.contains_key(*n)).collect();
        let changed: Vec<(&String, String)> = agents
            .iter()
            .map(|(name, text)| (name, self.render(text)))
            .filter(|(name, body)| {
                fs::read_to_string(dir.join(name))
                    .ok()
                    .is_none_or(|cur| cur != *body)
            })
            .collect();
        let count = gone.len() + changed.len();
        if dry_run {
            return Ok(count);
        }
        fs::create_dir_all(&dir)?;
        let domain = gui_domain()?;
        for name in gone {
            bootout(&domain, name);
            let _ = fs::remove_file(dir.join(name));
            eprintln!("agent {}: removed", label(name));
        }
        for (name, body) in &changed {
            let path = dir.join(name);
            fs::write(&path, body)?;
            bootout(&domain, name);
            run(
                &format!("agent {}", label(name)),
                Command::new("/bin/launchctl")
                    .args(["bootstrap", &domain])
                    .arg(&path),
            );
        }
        write_list(&list, agents.keys().map(String::as_str))?;
        Ok(count)
    }
}

/// Unloads and deletes every agent recorded in `state`, and the managed fonts.
pub fn remove(state: &Path, home: &Path) -> Result<()> {
    let domain = gui_domain()?;
    for name in read_list(&state.join("launch-agents")) {
        bootout(&domain, &name);
        let _ = fs::remove_file(agents_dir(home).join(&name));
    }
    let fonts = fonts_dir(home);
    if fonts.exists() {
        fs::remove_dir_all(fonts)?;
    }
    Ok(())
}
