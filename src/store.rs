use std::collections::{HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::ops::AddAssign;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;

use crate::NIX_STORE;
use crate::nar::{FileRecord, HashingReader, Unpacker, make_readonly, remove_tree};
use crate::narinfo::{NarInfo, TrustedKey};
use crate::nixbase32;
use crate::path::{StorePath, scan_refs};

const ATTEMPTS: u32 = 4;

pub struct Store {
    pub root: PathBuf,
    root_str: String,
    _lock: File,
}

#[derive(Default, Clone, Copy)]
pub struct InstallStats {
    pub files: u64,
    pub patched: u64,
    pub resigned: u64,
    pub deduped_bytes: u64,
}

impl AddAssign for InstallStats {
    fn add_assign(&mut self, o: Self) {
        self.files += o.files;
        self.patched += o.patched;
        self.resigned += o.resigned;
        self.deduped_bytes += o.deduped_bytes;
    }
}

impl Store {
    /// Holds an exclusive lock on the store until dropped.
    pub fn open(root: &str) -> Result<Self> {
        ensure!(
            root.len() == NIX_STORE.len() && root.starts_with('/'),
            "store must be an absolute path of exactly {} bytes (like {NIX_STORE}), got {root:?}",
            NIX_STORE.len()
        );
        let meta = Path::new(root).join(".optstore");
        for dir in ["refs", "links"] {
            fs::create_dir_all(meta.join(dir)).with_context(|| {
                format!("creating {root} (needs: sudo install -d -o \"$USER\" {root})")
            })?;
        }
        let lock = File::create(meta.join("lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                eprintln!("waiting for another optstore to release {root}");
                lock.lock()?;
            }
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
        Ok(Self {
            root: root.into(),
            root_str: root.into(),
            _lock: lock,
        })
    }

    /// Accepts paths under `/nix/store` or this store, or bare base names.
    pub fn parse(&self, arg: &str) -> Result<StorePath> {
        let arg = match arg.strip_prefix(&self.root_str) {
            Some(rest) if rest.starts_with('/') => &rest[1..],
            _ => arg,
        };
        StorePath::parse(arg)
    }

    pub fn path(&self, p: &StorePath) -> PathBuf {
        self.root.join(p.as_str())
    }

    fn meta(&self, p: &StorePath) -> PathBuf {
        self.root.join(".optstore/refs").join(p.as_str())
    }

    fn links(&self) -> PathBuf {
        self.root.join(".optstore/links")
    }

    pub fn present(&self, p: &StorePath) -> bool {
        self.meta(p).exists() && fs::symlink_metadata(self.path(p)).is_ok()
    }

    pub fn refs(&self, p: &StorePath) -> Result<Vec<StorePath>> {
        fs::read_to_string(self.meta(p))?
            .lines()
            .map(StorePath::parse)
            .collect()
    }

    pub fn rewrite(&self, s: &str) -> String {
        s.replace(NIX_STORE, &self.root_str)
    }

    /// Empty staging location for `p`, on the store's filesystem.
    pub fn staging(&self, p: &StorePath) -> Result<PathBuf> {
        let tmp = self.root.join(format!(".tmp-{p}"));
        if fs::symlink_metadata(&tmp).is_ok() {
            remove_tree(&tmp)?;
        }
        Ok(tmp)
    }

    /// Makes `tmp` read-only and moves it into place as `p`.
    pub fn commit(&self, p: &StorePath, tmp: &Path, refs: &[StorePath]) -> Result<()> {
        make_readonly(tmp)?;
        let refs: Vec<&str> = refs.iter().map(StorePath::as_str).collect();
        fs::write(self.meta(p), refs.join("\n"))?;
        fs::rename(tmp, self.path(p))?;
        Ok(())
    }

    /// Writes `rendered` as the output of `p`; references are scanned from the original `text`.
    pub fn put_generated(
        &self,
        p: &StorePath,
        destination: &str,
        text: &str,
        rendered: &str,
        executable: bool,
    ) -> Result<bool> {
        if self.present(p) {
            return Ok(false);
        }
        let tmp = self.staging(p)?;
        let file = if destination.is_empty() {
            tmp.clone()
        } else {
            let f = tmp.join(destination.trim_start_matches('/'));
            fs::create_dir_all(f.parent().context("destination parent")?)?;
            f
        };
        fs::write(&file, rendered)?;
        fs::set_permissions(
            &file,
            fs::Permissions::from_mode(if executable { 0o755 } else { 0o644 }),
        )?;
        let refs: Vec<StorePath> = scan_refs(text).into_iter().filter(|r| r != p).collect();
        self.commit(p, &tmp, &refs)?;
        Ok(true)
    }

    /// Unpacks a NAR into the store, checking its size and `sha256:<nixbase32>` hash.
    pub fn install_nar(
        &self,
        p: &StorePath,
        nar: impl Read,
        nar_size: u64,
        nar_hash: &str,
        refs: &[StorePath],
    ) -> Result<InstallStats> {
        let tmp = self.staging(p)?;
        let result = (|| {
            let mut un = Unpacker::new(HashingReader::new(nar), &self.root_str);
            un.unpack(&tmp)?;
            let (reader, stats) = un.into_inner();
            ensure!(
                reader.count == nar_size,
                "nar size {} != {nar_size}",
                reader.count
            );
            let got = format!("sha256:{}", nixbase32::encode(&reader.finish()));
            ensure!(got == nar_hash, "nar hash mismatch: {got} != {nar_hash}");
            let (signed, plain): (Vec<&FileRecord>, Vec<&FileRecord>) =
                stats.files.iter().partition(|f| f.macho_patched);
            let signed: Vec<&Path> = signed.iter().map(|f| f.path.as_path()).collect();
            codesign(&signed)?;
            let deduped_bytes = self.dedup(&plain)?;
            self.commit(p, &tmp, refs)?;
            Ok(InstallStats {
                files: stats.files.len() as u64,
                patched: stats.patched,
                resigned: signed.len() as u64,
                deduped_bytes,
            })
        })();
        if result.is_err() && fs::symlink_metadata(&tmp).is_ok() {
            let _ = remove_tree(&tmp);
        }
        result
    }

    /// Hard-links files with identical contents and mode to one inode under `.optstore/links`.
    fn dedup(&self, files: &[&FileRecord]) -> Result<u64> {
        let links = self.links();
        let mut saved = 0;
        for f in files.iter().filter(|f| f.size > 0) {
            let key = format!(
                "{}{}",
                nixbase32::encode(&f.digest),
                if f.executable { "x" } else { "" }
            );
            let link = links.join(key);
            match fs::hard_link(&f.path, &link) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let tmp = f.path.with_file_name(".optstore-link");
                    if fs::hard_link(&link, &tmp).is_ok() {
                        fs::rename(&tmp, &f.path)?;
                        saved += f.size;
                    }
                }
                _ => {}
            }
        }
        Ok(saved)
    }

    /// Deletes every store path and all bookkeeping; returns how many paths were removed.
    pub fn clear(&self) -> Result<usize> {
        let mut removed = 0;
        for e in fs::read_dir(&self.root)? {
            let path = e?.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            removed += usize::from(StorePath::parse(&name).is_ok());
            remove_tree(&path)?;
        }
        Ok(removed)
    }

    pub fn closure(&self, roots: &[StorePath]) -> Result<HashSet<StorePath>> {
        let mut seen = HashSet::new();
        let mut stack = roots.to_vec();
        while let Some(p) = stack.pop() {
            if !seen.contains(&p) {
                stack.extend(self.refs(&p)?);
                seen.insert(p);
            }
        }
        Ok(seen)
    }

    /// Deletes store paths outside the closure of `live_roots`, then unshared dedup links.
    pub fn gc(&self, live_roots: &[StorePath]) -> Result<GcStats> {
        let live = self.closure(live_roots)?;
        let (mut removed, mut kept) = (0, 0);
        for e in fs::read_dir(&self.root)? {
            let name = e?.file_name().to_string_lossy().into_owned();
            if name.starts_with(".tmp-") {
                remove_tree(&self.root.join(&name))?;
                continue;
            }
            let Ok(p) = StorePath::parse(&name) else {
                continue;
            };
            if live.contains(&p) {
                kept += 1;
            } else {
                let _ = fs::remove_file(self.meta(&p));
                remove_tree(&self.path(&p))?;
                removed += 1;
            }
        }
        for e in fs::read_dir(self.links())? {
            let e = e?;
            if e.metadata()?.nlink() == 1 {
                fs::remove_file(e.path())?;
            }
        }
        Ok(GcStats { removed, kept })
    }
}

pub struct Plan {
    pub paths: usize,
    pub nar_bytes: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct GcStats {
    pub removed: usize,
    pub kept: usize,
}

pub struct Fetcher<'a> {
    pub store: &'a Store,
    caches: Vec<String>,
    keys: Vec<TrustedKey>,
    pool: rayon::ThreadPool,
    agent: ureq::Agent,
    progress: ProgressBar,
}

struct Found {
    cache: String,
    info: NarInfo,
}

impl<'a> Fetcher<'a> {
    pub fn new(
        store: &'a Store,
        caches: Vec<String>,
        keys: Vec<TrustedKey>,
        jobs: usize,
    ) -> Result<Self> {
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        Ok(Self {
            store,
            caches: caches
                .into_iter()
                .map(|c| c.trim_end_matches('/').to_owned())
                .collect(),
            keys,
            pool: rayon::ThreadPoolBuilder::new()
                .num_threads(jobs.max(1))
                .build()?,
            agent: ureq::Agent::config_builder().tls_config(tls).build().into(),
            progress: ProgressBar::hidden(),
        })
    }

    fn log(&self, msg: &str) {
        self.progress.suspend(|| eprintln!("{msg}"));
    }

    fn retry<T>(&self, what: &str, mut f: impl FnMut() -> Result<T>) -> Result<T> {
        let mut delay = Duration::from_secs(1);
        let mut attempt = 1;
        loop {
            match f() {
                Err(e) if attempt < ATTEMPTS && is_transient(&e) => {
                    self.log(&format!("retry {attempt}/{}: {what}: {e:#}", ATTEMPTS - 1));
                    thread::sleep(delay);
                    delay *= 2;
                    attempt += 1;
                }
                r => return r.with_context(|| what.to_owned()),
            }
        }
    }

    pub fn get_text(&self, url: &str) -> Result<String> {
        self.retry(url, || {
            Ok(self.agent.get(url).call()?.body_mut().read_to_string()?)
        })
    }

    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        self.retry(url, || {
            let mut out = Vec::new();
            self.agent
                .get(url)
                .call()?
                .into_body()
                .into_reader()
                .read_to_end(&mut out)?;
            Ok(out)
        })
    }

    fn narinfo(&self, p: &StorePath) -> Result<Option<Found>> {
        for cache in &self.caches {
            let url = format!("{cache}/{}.narinfo", p.hash());
            let text = self.retry(&url, || match self.agent.get(&url).call() {
                Ok(mut resp) => Ok(Some(resp.body_mut().read_to_string()?)),
                Err(ureq::Error::StatusCode(404)) => Ok(None),
                Err(e) => Err(e.into()),
            })?;
            let Some(text) = text else { continue };
            let info = NarInfo::parse(&text)?;
            ensure!(
                info.store_path == format!("{NIX_STORE}/{p}"),
                "{url} is for {}",
                info.store_path
            );
            info.verify(&self.keys)?;
            return Ok(Some(Found {
                cache: cache.clone(),
                info,
            }));
        }
        Ok(None)
    }

    fn resolve(
        &self,
        roots: &[StorePath],
        keep_going: bool,
    ) -> Result<(Vec<StorePath>, HashMap<StorePath, Found>)> {
        let root_set: HashSet<&StorePath> = roots.iter().collect();
        let mut kept_roots = Vec::new();
        let mut seen = HashSet::new();
        let mut missing = HashMap::new();
        let mut level = roots.to_vec();
        while !level.is_empty() {
            level.retain(|p| seen.insert(p.clone()));
            let (local, remote): (Vec<StorePath>, Vec<StorePath>) =
                level.drain(..).partition(|p| self.store.present(p));
            let mut next = Vec::new();
            for p in local {
                next.extend(self.store.refs(&p)?);
                if root_set.contains(&p) {
                    kept_roots.push(p);
                }
            }
            let found: Vec<Result<Option<Found>>> = self
                .pool
                .install(|| remote.par_iter().map(|p| self.narinfo(p)).collect());
            for (p, found) in remote.into_iter().zip(found) {
                match found.with_context(|| format!("looking up {p}"))? {
                    Some(f) => {
                        next.extend(f.info.references.iter().cloned());
                        if root_set.contains(&p) {
                            kept_roots.push(p.clone());
                        }
                        missing.insert(p, f);
                    }
                    None if keep_going && root_set.contains(&p) => {
                        eprintln!("skip (not in any cache): {p}");
                    }
                    None => bail!("not in any cache: {p}"),
                }
            }
            level = next;
        }
        Ok((kept_roots, missing))
    }

    /// What `fetch` would download.
    pub fn plan(&self, roots: &[StorePath]) -> Result<Plan> {
        let (_, missing) = self.resolve(roots, true)?;
        Ok(Plan {
            paths: missing.len(),
            nar_bytes: missing.values().map(|f| f.info.nar_size).sum(),
        })
    }

    /// Fetches the closures of `roots`; returns the roots now present.
    pub fn fetch(&mut self, roots: &[StorePath], keep_going: bool) -> Result<Vec<StorePath>> {
        let t0 = Instant::now();
        let (kept, missing) = self.resolve(roots, keep_going)?;
        let t1 = Instant::now();
        let nar_bytes: u64 = missing.values().map(|f| f.info.nar_size).sum();
        eprintln!(
            "resolved {} roots in {:.1}s; fetching {} paths ({} MiB unpacked)",
            kept.len(),
            (t1 - t0).as_secs_f64(),
            missing.len(),
            nar_bytes >> 20,
        );
        if missing.is_empty() {
            return Ok(kept);
        }
        self.progress = ProgressBar::new(nar_bytes).with_style(ProgressStyle::with_template(
            "{bar:30} {binary_bytes}/{binary_total_bytes} {binary_bytes_per_sec} eta {eta}",
        )?);
        let todo: Vec<(&StorePath, &Found)> = missing.iter().collect();
        let results: Vec<Result<InstallStats>> = self.pool.install(|| {
            todo.par_iter()
                .map(|(p, f)| {
                    self.install(p, f)
                        .with_context(|| format!("installing {p}"))
                })
                .collect()
        });
        self.progress.finish_and_clear();
        let mut total = InstallStats::default();
        for r in results {
            total += r?;
        }
        eprintln!(
            "installed {} paths in {:.1}s: files={} patched={} resigned={} deduped={} MiB",
            todo.len(),
            t1.elapsed().as_secs_f64(),
            total.files,
            total.patched,
            total.resigned,
            total.deduped_bytes >> 20,
        );
        Ok(kept)
    }

    fn install(&self, p: &StorePath, found: &Found) -> Result<InstallStats> {
        let info = &found.info;
        let url = format!("{}/{}", found.cache, info.url);
        let mut retried = false;
        self.retry(&url, || {
            if retried {
                self.progress.inc_length(info.nar_size);
            }
            retried = true;
            let body = self.agent.get(&url).call()?.into_body().into_reader();
            let decoded: Box<dyn Read> = match info.compression.as_str() {
                "xz" => Box::new(xz2::read::XzDecoder::new(body)),
                "zstd" => Box::new(zstd::Decoder::new(body)?),
                "none" => Box::new(body),
                c => bail!("unsupported compression {c}"),
            };
            self.store.install_nar(
                p,
                self.progress.wrap_read(decoded),
                info.nar_size,
                &info.nar_hash,
                &info.references,
            )
        })
    }
}

fn is_transient(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        if let Some(u) = c.downcast_ref::<ureq::Error>() {
            match u {
                ureq::Error::StatusCode(code) => *code == 429 || *code >= 500,
                ureq::Error::Io(_)
                | ureq::Error::Timeout(_)
                | ureq::Error::ConnectionFailed
                | ureq::Error::HostNotFound => true,
                _ => false,
            }
        } else {
            c.is::<io::Error>()
        }
    })
}

#[cfg(target_os = "macos")]
fn codesign(files: &[&Path]) -> Result<()> {
    use std::process::Command;
    let sign = |extra: &[&str], chunk: &[&Path]| {
        Command::new("/usr/bin/codesign")
            .args(["-f", "-s", "-"])
            .args(extra)
            .args(chunk)
            .output()
    };
    for chunk in files.chunks(256) {
        let out = sign(
            &["--preserve-metadata=entitlements,requirements,flags,runtime"],
            chunk,
        )?;
        if out.status.success() {
            continue;
        }
        for f in chunk {
            let out = sign(&[], std::slice::from_ref(f))?;
            ensure!(
                out.status.success(),
                "codesign {}: {}",
                f.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
#[allow(clippy::unnecessary_wraps)]
fn codesign(_files: &[&Path]) -> Result<()> {
    Ok(())
}
