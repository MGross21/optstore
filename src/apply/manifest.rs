use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Component, Path};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::prebuilt::Prebuilt;

/// Output of the nix-darwin module's `optstore.manifest`.
#[derive(Deserialize)]
pub struct Manifest {
    #[serde(default = "default_caches")]
    pub caches: Vec<String>,
    #[serde(default = "default_keys")]
    pub keys: Vec<String>,
    pub(super) packages: Vec<String>,
    #[serde(default)]
    pub(super) generated: Vec<Generated>,
    #[serde(default)]
    pub(super) prebuilt: Vec<Prebuilt>,
    #[serde(default)]
    pub(super) files: BTreeMap<HomePath, FileEntry>,
    /// Home rc file -> nix-darwin's /etc counterpart, emulated under the state directory.
    #[serde(default)]
    pub(super) shell: BTreeMap<HomePath, String>,
    #[serde(default, rename = "launchAgents")]
    pub(super) launch_agents: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) defaults: Defaults,
    #[serde(default)]
    pub(super) brewfile: String,
    #[serde(default)]
    pub(super) fonts: Vec<String>,
    #[serde(default)]
    pub(super) unresolved: Vec<String>,
    #[serde(default)]
    pub(super) unsupported: Vec<String>,
    #[serde(skip)]
    pub(super) raw: String,
}

#[derive(Deserialize)]
pub(super) struct Generated {
    pub path: String,
    pub destination: String,
    pub text: String,
    #[serde(default)]
    pub executable: bool,
}

#[derive(Deserialize, Clone)]
#[serde(tag = "type", rename_all = "lowercase")]
pub(super) enum FileEntry {
    Text {
        text: String,
        #[serde(default)]
        executable: bool,
    },
    Symlink {
        target: String,
    },
    /// Directory whose entries are copied (APFS clones on macOS) instead of linked.
    Copy {
        target: String,
    },
}

impl FileEntry {
    pub fn source(&self) -> &str {
        match self {
            Self::Text { text, .. } => text,
            Self::Symlink { target } | Self::Copy { target } => target,
        }
    }
}

#[derive(Deserialize, Default)]
pub(super) struct Defaults {
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub system: String,
}

/// A relative path inside the home directory with no `..`, `.` or root components.
#[derive(Deserialize, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[serde(try_from = "String")]
pub struct HomePath(String);

impl HomePath {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for HomePath {
    type Error = anyhow::Error;

    fn try_from(s: String) -> Result<Self> {
        let clean = !s.is_empty()
            && Path::new(&s)
                .components()
                .all(|c| matches!(c, Component::Normal(_)));
        if !clean {
            bail!("unsafe home path {s:?}");
        }
        Ok(Self(s))
    }
}

impl AsRef<Path> for HomePath {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for HomePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn default_caches() -> Vec<String> {
    vec![crate::DEFAULT_CACHE.to_owned()]
}

fn default_keys() -> Vec<String> {
    vec![crate::DEFAULT_KEY.to_owned()]
}

impl Manifest {
    pub fn parse(raw: String) -> Result<Self> {
        let mut m: Self = serde_json::from_str(&raw).context("parsing manifest")?;
        m.raw = raw;
        Ok(m)
    }

    /// Reads a manifest file, or stdin for `-`.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = if path == Path::new("-") {
            std::io::read_to_string(std::io::stdin())?
        } else {
            fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?
        };
        Self::parse(raw)
    }

    /// Every text that may reference store paths.
    pub(super) fn texts(&self) -> impl Iterator<Item = &str> {
        self.files
            .values()
            .map(FileEntry::source)
            .chain(self.launch_agents.values().map(String::as_str))
            .chain(self.generated.iter().map(|g| g.text.as_str()))
            .chain(self.shell.values().map(String::as_str))
            .chain([self.defaults.user.as_str(), self.defaults.system.as_str()])
    }
}

#[cfg(test)]
mod tests {
    use super::HomePath;

    #[test]
    fn home_paths() {
        for ok in [
            ".zshrc",
            ".config/git/config",
            "Applications/Home Manager Apps",
        ] {
            HomePath::try_from(ok.to_owned()).unwrap();
        }
        for bad in ["", "/etc/zshrc", "../x", "a/../../b", "./x"] {
            assert!(HomePath::try_from(bad.to_owned()).is_err(), "{bad}");
        }
    }
}
