use std::fmt;
use std::str::FromStr;

use anyhow::{Error, Result, ensure};

use crate::NIX_STORE;
use crate::nixbase32::ALPHABET;

/// Base name of a store path: `<32-char nixbase32 hash>-<name>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StorePath(String);

impl StorePath {
    /// Accepts a bare base name or a path under `/nix/store`; anything after the base is ignored.
    pub fn parse(s: &str) -> Result<Self> {
        let rest = s
            .strip_prefix(NIX_STORE)
            .and_then(|r| r.strip_prefix('/'))
            .unwrap_or(s);
        let base = rest.split('/').next().unwrap_or_default();
        ensure!(is_base(base.as_bytes()), "not a store path: {s}");
        Ok(Self(base.to_owned()))
    }

    pub fn hash(&self) -> &str {
        &self.0[..32]
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn is_name_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"+-._?=".contains(&c)
}

fn is_base(b: &[u8]) -> bool {
    b.len() > 33
        && b[..32].iter().all(|c| ALPHABET.contains(c))
        && b[32] == b'-'
        && b[33..].iter().copied().all(is_name_byte)
}

impl FromStr for StorePath {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Distinct store paths referenced as `/nix/store/<base>` in `text`, sorted.
pub fn scan_refs(text: &str) -> Vec<StorePath> {
    let prefix = format!("{NIX_STORE}/");
    let bytes = text.as_bytes();
    let mut out: Vec<StorePath> = memchr::memmem::find_iter(bytes, prefix.as_bytes())
        .filter_map(|i| {
            let rest = &bytes[i + prefix.len()..];
            let end = rest
                .iter()
                .position(|&c| !is_name_byte(c))
                .unwrap_or(rest.len());
            let base = &rest[..end];
            is_base(base).then(|| StorePath(String::from_utf8_lossy(base).into_owned()))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::{StorePath, scan_refs};

    const BASE: &str = "0w75j54iz5v5l2q0c1q2lmyc0rhyg8vm-foo-1.0";

    #[test]
    fn parses_forms() {
        for s in [
            BASE.to_owned(),
            format!("/nix/store/{BASE}"),
            format!("/nix/store/{BASE}/bin/foo"),
        ] {
            assert_eq!(StorePath::parse(&s).unwrap().as_str(), BASE);
        }
        assert_eq!(StorePath::parse(BASE).unwrap().hash().len(), 32);
        assert!(StorePath::parse("/nix/store/short").is_err());
        assert!(StorePath::parse("eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-bad").is_err());
    }

    #[test]
    fn finds_unique_refs() {
        let text = format!(
            "a=/nix/store/{BASE}/bin/foo:\"/nix/store/{BASE}\" /nix/store/short /nix/store/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-bad"
        );
        assert_eq!(scan_refs(&text), [StorePath::parse(BASE).unwrap()]);
    }
}
