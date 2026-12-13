use std::collections::BTreeMap;
use std::fs;
use std::io::{Cursor, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::nixbase32;
use crate::path::StorePath;
use crate::store::Fetcher;

/// An upstream release artifact installed as the output of a store path, without building it.
#[derive(Deserialize)]
pub struct Prebuilt {
    pub path: String,
    pub url: String,
    /// SRI (`sha256-<base64>`) or `sha256:<nixbase32>` hash of the download.
    pub hash: String,
    /// Output-relative destination -> archive member; an empty member is the download itself.
    /// Destinations under `bin/` are executable.
    pub files: BTreeMap<String, String>,
}

impl Prebuilt {
    /// Installs into the store unless present; returns whether it was installed.
    pub fn install(&self, fetcher: &Fetcher) -> Result<bool> {
        let store = fetcher.store;
        let p = StorePath::parse(&self.path)?;
        if store.present(&p) {
            return Ok(false);
        }
        for dest in self.files.keys() {
            ensure!(is_relative(dest), "unsafe destination {dest:?}");
        }
        let data = fetcher.get_bytes(&self.url)?;
        verify_hash(&self.hash, &data).with_context(|| self.url.clone())?;
        let tmp = store.staging(&p)?;
        let result = (|| {
            fs::create_dir(&tmp)?;
            let mut wanted: BTreeMap<&str, &str> = self
                .files
                .iter()
                .map(|(dest, member)| (member.trim_start_matches("./"), dest.as_str()))
                .collect();
            if let Some(dest) = wanted.remove("") {
                write_file(&tmp.join(dest), &mut &data[..], 0o755)?;
            }
            if !wanted.is_empty() {
                let mut archive = tar::Archive::new(decompress(&self.url, &data)?);
                for entry in archive.entries()? {
                    let mut entry = entry?;
                    let name = entry.path()?.to_string_lossy().into_owned();
                    let Some(dest) = wanted.remove(name.trim_start_matches("./")) else {
                        continue;
                    };
                    let mode = entry.header().mode()? & 0o777
                        | if dest.starts_with("bin/") { 0o755 } else { 0 };
                    write_file(&tmp.join(dest), &mut entry, mode)?;
                }
            }
            ensure!(
                wanted.is_empty(),
                "{} has no {:?}",
                self.url,
                wanted.keys().collect::<Vec<_>>()
            );
            store.commit(&p, &tmp, &[])
        })();
        if result.is_err() {
            let _ = crate::nar::remove_tree(&tmp);
        }
        result.map(|()| true)
    }
}

fn is_relative(p: &str) -> bool {
    !p.is_empty()
        && Path::new(p)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn verify_hash(expected: &str, data: &[u8]) -> Result<()> {
    let digest: [u8; 32] = Sha256::digest(data).into();
    let ok = if let Some(b64) = expected.strip_prefix("sha256-") {
        STANDARD.decode(b64)? == digest
    } else if let Some(b32) = expected.strip_prefix("sha256:") {
        nixbase32::encode(&digest) == b32
    } else {
        bail!("unsupported hash {expected:?}; want sha256");
    };
    ensure!(ok, "hash mismatch: expected {expected}");
    Ok(())
}

#[allow(clippy::case_sensitive_file_extension_comparisons)]
fn decompress<'a>(url: &str, data: &'a [u8]) -> Result<Box<dyn Read + 'a>> {
    let name = url.rsplit('/').next().unwrap_or(url).to_ascii_lowercase();
    Ok(if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        Box::new(flate2::read::GzDecoder::new(data))
    } else if name.ends_with(".tar.xz") {
        Box::new(xz2::read::XzDecoder::new(data))
    } else if name.ends_with(".tar.zst") {
        Box::new(zstd::Decoder::new(Cursor::new(data))?)
    } else if name.ends_with(".tar") {
        Box::new(data)
    } else {
        bail!("{name}: unsupported archive; use .tar[.gz|.xz|.zst] or an empty member")
    })
}

fn write_file(path: &Path, r: &mut impl Read, mode: u32) -> Result<()> {
    fs::create_dir_all(path.parent().context("destination parent")?)?;
    let mut out = fs::File::create(path)?;
    std::io::copy(r, &mut out)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{is_relative, verify_hash};

    #[test]
    fn hashes() {
        let sri = "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
        verify_hash(sri, b"").unwrap();
        verify_hash(
            "sha256:0mdqa9w1p6cmli6976v4wi0sw9r4p5prkj7lzfd1877wk11c9c73",
            b"",
        )
        .unwrap();
        assert!(verify_hash(sri, b"x").is_err());
        assert!(verify_hash("md5-AAAA", b"").is_err());
    }

    #[test]
    fn destinations() {
        assert!(is_relative("bin/tool"));
        assert!(!is_relative("../x"));
        assert!(!is_relative("/bin/x"));
    }
}
