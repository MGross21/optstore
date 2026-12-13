use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};

use crate::NIX_STORE;
use crate::path::StorePath;

pub struct NarInfo {
    pub store_path: String,
    pub url: String,
    pub compression: String,
    pub nar_hash: String,
    pub nar_size: u64,
    pub references: Vec<StorePath>,
    sigs: Vec<String>,
}

impl NarInfo {
    pub fn parse(text: &str) -> Result<Self> {
        let (mut store_path, mut url, mut compression, mut nar_hash) = (None, None, None, None);
        let (mut nar_size, mut references, mut sigs) = (None, Vec::new(), Vec::new());
        for line in text.lines() {
            let Some((k, v)) = line.split_once(": ") else {
                continue;
            };
            match k {
                "StorePath" => store_path = Some(v.to_owned()),
                "URL" => url = Some(v.to_owned()),
                "Compression" => compression = Some(v.to_owned()),
                "NarHash" => nar_hash = Some(v.to_owned()),
                "NarSize" => nar_size = Some(v.parse()?),
                "References" => {
                    references = v
                        .split_whitespace()
                        .map(StorePath::parse)
                        .collect::<Result<_>>()?;
                }
                "Sig" => sigs.push(v.to_owned()),
                _ => {}
            }
        }
        Ok(Self {
            store_path: store_path.context("narinfo: missing StorePath")?,
            url: url.context("narinfo: missing URL")?,
            compression: compression.unwrap_or_else(|| "bzip2".into()),
            nar_hash: nar_hash.context("narinfo: missing NarHash")?,
            nar_size: nar_size.context("narinfo: missing NarSize")?,
            references,
            sigs,
        })
    }

    fn fingerprint(&self) -> String {
        let refs: Vec<String> = self
            .references
            .iter()
            .map(|r| format!("{NIX_STORE}/{r}"))
            .collect();
        format!(
            "1;{};{};{};{}",
            self.store_path,
            self.nar_hash,
            self.nar_size,
            refs.join(",")
        )
    }

    pub fn verify(&self, keys: &[TrustedKey]) -> Result<()> {
        let fp = self.fingerprint();
        for sig in &self.sigs {
            let Some((name, b64)) = sig.split_once(':') else {
                continue;
            };
            let Some(key) = keys.iter().find(|k| k.name == name) else {
                continue;
            };
            let bytes: [u8; 64] = STANDARD
                .decode(b64)?
                .try_into()
                .map_err(|_| anyhow!("bad signature length"))?;
            if key
                .key
                .verify(fp.as_bytes(), &Signature::from_bytes(&bytes))
                .is_ok()
            {
                return Ok(());
            }
        }
        bail!("{}: no valid signature from a trusted key", self.store_path)
    }
}

pub struct TrustedKey {
    name: String,
    key: VerifyingKey,
}

impl TrustedKey {
    pub fn parse(s: &str) -> Result<Self> {
        let (name, b64) = s.split_once(':').context("key must be name:base64")?;
        let bytes: [u8; 32] = STANDARD
            .decode(b64)?
            .try_into()
            .map_err(|_| anyhow!("bad public key length"))?;
        Ok(Self {
            name: name.to_owned(),
            key: VerifyingKey::from_bytes(&bytes)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{NarInfo, TrustedKey};

    const HELLO: &str = include_str!("testdata/hello.narinfo");
    const NIXOS_KEY: &str = "cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=";
    const OTHER_KEY: &str =
        "nix-community.cachix.org-1:mB9FSh9qf2dCimDSUo8Zy7bkq5CX+/rkCWyvRCYg3Fs=";

    fn key(k: &str) -> Vec<TrustedKey> {
        vec![TrustedKey::parse(k).unwrap()]
    }

    #[test]
    fn parses_fields() {
        let ni = NarInfo::parse(HELLO).unwrap();
        assert!(ni.store_path.ends_with("-hello-2.12.3"));
        assert_eq!(ni.compression, "zstd");
        assert_eq!(ni.nar_size, 279_592);
        assert_eq!(ni.references.len(), 2);
    }

    #[test]
    fn accepts_genuine_signature() {
        NarInfo::parse(HELLO)
            .unwrap()
            .verify(&key(NIXOS_KEY))
            .unwrap();
    }

    #[test]
    fn rejects_tampered_hash() {
        let mut ni = NarInfo::parse(HELLO).unwrap();
        ni.nar_hash = ni.nar_hash.replace('0', "1");
        assert!(ni.verify(&key(NIXOS_KEY)).is_err());
    }

    #[test]
    fn rejects_untrusted_key() {
        let renamed = OTHER_KEY.replace("nix-community.cachix.org-1", "cache.nixos.org-1");
        assert!(
            NarInfo::parse(HELLO)
                .unwrap()
                .verify(&key(&renamed))
                .is_err()
        );
    }
}
