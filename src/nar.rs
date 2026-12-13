use std::fs;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail, ensure};
use memchr::memmem;
use sha2::{Digest, Sha256};

use crate::NIX_STORE;

pub struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
    pub count: u64,
}

impl<R: Read> HashingReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            count: 0,
        }
    }

    pub fn finish(self) -> [u8; 32] {
        self.hasher.finalize().into()
    }
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        self.count += n as u64;
        Ok(n)
    }
}

pub struct FileRecord {
    pub path: PathBuf,
    pub digest: [u8; 32],
    pub size: u64,
    pub executable: bool,
    pub macho_patched: bool,
}

#[derive(Default)]
pub struct Stats {
    pub patched: u64,
    pub files: Vec<FileRecord>,
}

pub struct Unpacker<'a, R> {
    r: R,
    dest: &'a [u8],
    buf: Vec<u8>,
    chunk: usize,
    pub stats: Stats,
}

const TOKEN_MAX: u64 = 4096;
const CHUNK: usize = 1 << 20;

impl<'a, R: Read> Unpacker<'a, R> {
    /// `dest` replaces every `/nix/store` and must be the same length.
    pub fn new(r: R, dest: &'a str) -> Self {
        assert_eq!(dest.len(), NIX_STORE.len());
        Self {
            r,
            dest: dest.as_bytes(),
            buf: Vec::new(),
            chunk: CHUNK,
            stats: Stats::default(),
        }
    }

    #[must_use]
    pub fn with_chunk(mut self, chunk: usize) -> Self {
        self.chunk = chunk.max(1);
        self
    }

    pub fn into_inner(self) -> (R, Stats) {
        (self.r, self.stats)
    }

    fn u64(&mut self) -> Result<u64> {
        let mut b = [0u8; 8];
        self.r.read_exact(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn padding(&mut self, len: u64) -> Result<()> {
        let pad = usize::try_from((8 - len % 8) % 8)?;
        let mut p = [0u8; 8];
        self.r.read_exact(&mut p[..pad])?;
        ensure!(p.iter().all(|&b| b == 0), "nar: nonzero padding");
        Ok(())
    }

    fn token(&mut self) -> Result<Vec<u8>> {
        let len = self.u64()?;
        ensure!(len <= TOKEN_MAX, "nar: token too long ({len})");
        let mut buf = vec![0u8; usize::try_from(len)?];
        self.r.read_exact(&mut buf)?;
        self.padding(len)?;
        Ok(buf)
    }

    fn expect(&mut self, want: &[u8]) -> Result<()> {
        let got = self.token()?;
        ensure!(
            got == want,
            "nar: expected {:?}, got {:?}",
            String::from_utf8_lossy(want),
            String::from_utf8_lossy(&got)
        );
        Ok(())
    }

    fn rewrite(&self, data: &mut [u8]) -> Option<usize> {
        let hits: Vec<usize> = memmem::find_iter(data, NIX_STORE.as_bytes()).collect();
        for &i in &hits {
            data[i..i + self.dest.len()].copy_from_slice(self.dest);
        }
        hits.last().map(|i| i + self.dest.len())
    }

    /// Streams `len` bytes to `out`, rewriting the store prefix across chunk boundaries.
    fn copy_contents(&mut self, len: u64, out: &mut impl Write) -> Result<([u8; 32], bool, bool)> {
        let carry = NIX_STORE.len() - 1;
        let mut hasher = Sha256::new();
        let mut head = [0u8; 8];
        let mut patched = false;
        let mut remaining = len;
        let mut buf = std::mem::take(&mut self.buf);
        buf.clear();
        while remaining > 0 {
            let start = buf.len();
            let n = usize::try_from(remaining.min(self.chunk as u64))?;
            buf.resize(start + n, 0);
            self.r.read_exact(&mut buf[start..])?;
            if start == 0 && remaining == len {
                let k = buf.len().min(8);
                head[..k].copy_from_slice(&buf[..k]);
            }
            remaining -= n as u64;
            let safe = self.rewrite(&mut buf);
            patched |= safe.is_some();
            let flush = if remaining == 0 {
                buf.len()
            } else {
                buf.len().saturating_sub(carry).max(safe.unwrap_or(0))
            };
            out.write_all(&buf[..flush])?;
            hasher.update(&buf[..flush]);
            buf.drain(..flush);
        }
        self.buf = buf;
        self.padding(len)?;
        Ok((hasher.finalize().into(), patched, is_macho(&head)))
    }

    pub fn unpack(&mut self, path: &Path) -> Result<()> {
        self.expect(b"nix-archive-1")?;
        self.node(path)
    }

    fn node(&mut self, path: &Path) -> Result<()> {
        self.expect(b"(")?;
        self.expect(b"type")?;
        match self.token()?.as_slice() {
            b"regular" => {
                let mut tok = self.token()?;
                let mut executable = false;
                if tok == b"executable" {
                    self.expect(b"")?;
                    executable = true;
                    tok = self.token()?;
                }
                ensure!(tok == b"contents", "nar: expected contents");
                let size = self.u64()?;
                let mut out = File::create(path)?;
                let (digest, patched, macho) = self.copy_contents(size, &mut out)?;
                drop(out);
                fs::set_permissions(
                    path,
                    fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
                )?;
                self.stats.patched += u64::from(patched);
                self.stats.files.push(FileRecord {
                    path: path.to_owned(),
                    digest,
                    size,
                    executable,
                    macho_patched: patched && macho,
                });
                self.expect(b")")?;
            }
            b"symlink" => {
                self.expect(b"target")?;
                let mut target = self.token()?;
                self.rewrite(&mut target);
                symlink(String::from_utf8(target)?, path)?;
                self.expect(b")")?;
            }
            b"directory" => {
                fs::create_dir(path)?;
                loop {
                    match self.token()?.as_slice() {
                        b")" => break,
                        b"entry" => {
                            self.expect(b"(")?;
                            self.expect(b"name")?;
                            let name = String::from_utf8(self.token()?)?;
                            ensure!(
                                !name.is_empty()
                                    && name != "."
                                    && name != ".."
                                    && !name.contains('/'),
                                "nar: bad entry name {name:?}"
                            );
                            self.expect(b"node")?;
                            self.node(&path.join(name))?;
                            self.expect(b")")?;
                        }
                        other => bail!("nar: unexpected {:?}", String::from_utf8_lossy(other)),
                    }
                }
            }
            other => bail!("nar: unknown type {:?}", String::from_utf8_lossy(other)),
        }
        Ok(())
    }
}

fn is_macho(data: &[u8]) -> bool {
    match data.get(..8) {
        Some([0xcf | 0xce, 0xfa, 0xed, 0xfe, ..]) => true,
        Some([0xca, 0xfe, 0xba, 0xbe | 0xbf, a, b, c, d]) => {
            u32::from_be_bytes([*a, *b, *c, *d]) < 20
        }
        _ => false,
    }
}

pub fn make_readonly(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        for e in fs::read_dir(path)? {
            make_readonly(&e?.path())?;
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o555))
    } else if meta.is_file() {
        let mode = if meta.permissions().mode() & 0o111 != 0 {
            0o555
        } else {
            0o444
        };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    } else {
        Ok(())
    }
}

pub fn remove_tree(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        for e in fs::read_dir(path)? {
            remove_tree(&e?.path())?;
        }
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::{Unpacker, remove_tree};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn s(out: &mut Vec<u8>, b: &[u8]) {
        out.extend_from_slice(&(b.len() as u64).to_le_bytes());
        out.extend_from_slice(b);
        out.resize(out.len() + (8 - b.len() % 8) % 8, 0);
    }

    fn nar(entries: &[(&str, &[&[u8]])]) -> Vec<u8> {
        let mut out = Vec::new();
        for t in [&b"nix-archive-1"[..], b"(", b"type", b"directory"] {
            s(&mut out, t);
        }
        for (name, node) in entries {
            for t in [&b"entry"[..], b"(", b"name", name.as_bytes(), b"node", b"("] {
                s(&mut out, t);
            }
            for t in *node {
                s(&mut out, t);
            }
            s(&mut out, b")");
            s(&mut out, b")");
        }
        s(&mut out, b")");
        out
    }

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("optstore-test-{tag}-{}", std::process::id()))
    }

    #[test]
    fn unpacks_and_rewrites() {
        let data = nar(&[
            (
                "bin",
                &[
                    b"type",
                    b"regular",
                    b"executable",
                    b"",
                    b"contents",
                    b"#!/nix/store/x/bin/sh\n",
                ],
            ),
            ("doc", &[b"type", b"regular", b"contents", b"plain"]),
            (
                "link",
                &[b"type", b"symlink", b"target", b"/nix/store/y-lib"],
            ),
        ]);
        let dir = tmpdir("ok");
        let mut un = Unpacker::new(&data[..], "/tmp/store");
        un.unpack(&dir).unwrap();
        assert_eq!(un.stats.files.len(), 2);
        assert_eq!(
            fs::read_to_string(dir.join("bin")).unwrap(),
            "#!/tmp/store/x/bin/sh\n"
        );
        assert_eq!(
            fs::metadata(dir.join("bin")).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(
            fs::metadata(dir.join("doc")).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            fs::read_link(dir.join("link")).unwrap().to_str(),
            Some("/tmp/store/y-lib")
        );
        assert_eq!(un.stats.patched, 1);
        remove_tree(&dir).unwrap();
    }

    #[test]
    fn rewrites_across_chunk_boundaries() {
        let body = b"xx/nix/store/a /nix/store/b-/nix/stor/nix/store";
        let data = nar(&[("f", &[b"type", b"regular", b"contents", body])]);
        for chunk in 1..=body.len() {
            let dir = tmpdir(&format!("chunk{chunk}"));
            let mut un = Unpacker::new(&data[..], "/opt/store").with_chunk(chunk);
            un.unpack(&dir).unwrap();
            assert_eq!(
                fs::read(dir.join("f")).unwrap(),
                b"xx/opt/store/a /opt/store/b-/nix/stor/opt/store",
                "chunk {chunk}"
            );
            remove_tree(&dir).unwrap();
        }
    }

    #[test]
    fn rejects_path_traversal() {
        let data = nar(&[("..", &[b"type", b"regular", b"contents", b"x"])]);
        let dir = tmpdir("bad");
        assert!(Unpacker::new(&data[..], "/tmp/store").unpack(&dir).is_err());
        let _ = remove_tree(&dir);
    }
}
