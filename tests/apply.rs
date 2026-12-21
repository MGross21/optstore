use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use optstore::apply::{self, Manifest, Mode, Options};
use optstore::nixbase32;
use optstore::path::StorePath;
use optstore::profile::Profiles;
use optstore::store::{Fetcher, Store};
use sha2::{Digest, Sha256};

const HELLO: &str = "0w75j54iz5v5l2q0c1q2lmyc0rhyg8vm-hello";
const ZSHRC: &str = "1w75j54iz5v5l2q0c1q2lmyc0rhyg8vm-zshrc";
const LIB_A: &str = "2w75j54iz5v5l2q0c1q2lmyc0rhyg8vm-lib-a";
const LIB_B: &str = "3w75j54iz5v5l2q0c1q2lmyc0rhyg8vm-lib-b";

struct Env {
    store: String,
    dir: PathBuf,
}

impl Env {
    fn new(tag: u8) -> Self {
        let store = format!("/tmp/o{:03}{tag}", std::process::id() % 1000);
        assert_eq!(store.len(), 10);
        let dir = std::env::temp_dir().join(format!("optstore-it-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("home")).unwrap();
        Self { store, dir }
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        for d in [Path::new(&self.store), &self.dir] {
            let _ = chmod_tree(d);
            let _ = fs::remove_dir_all(d);
        }
    }
}

fn chmod_tree(p: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if fs::symlink_metadata(p)?.is_dir() {
        fs::set_permissions(p, fs::Permissions::from_mode(0o755))?;
        for e in fs::read_dir(p)? {
            chmod_tree(&e?.path())?;
        }
    }
    Ok(())
}

fn manifest_with(files: &str, shell: &str) -> Manifest {
    let json = format!(
        r#"{{
          "packages": ["/nix/store/{HELLO}"],
          "generated": [
            {{ "path": "/nix/store/{HELLO}", "destination": "/bin/hello", "text": "echo hi", "executable": true }},
            {{ "path": "/nix/store/{ZSHRC}", "destination": "", "text": "PATH=/nix/store/{HELLO}/bin" }}
          ],
          "files": {files},
          "shell": {shell}
        }}"#
    );
    Manifest::parse(json).unwrap()
}

fn manifest(files: &str) -> Manifest {
    manifest_with(files, "{}")
}

fn options(env: &Env) -> Options {
    let mut opts = Options::new(env.dir.join("home"));
    opts.brew = false;
    opts.macos = false;
    opts
}

fn run_with(env: &Env, m: &Manifest, opts: &Options) -> (Store, Profiles) {
    let store = Store::open(&env.store).unwrap();
    let state = env.dir.join("state");
    let profiles = Profiles::open(&state).unwrap();
    {
        let mut fetcher = Fetcher::new(&store, vec![], vec![], 2).unwrap();
        apply::apply(&mut fetcher, &profiles, &state, m, opts).unwrap();
    }
    (store, profiles)
}

fn run(env: &Env, m: &Manifest) -> (Store, Profiles) {
    run_with(env, m, &options(env))
}

#[test]
fn apply_rollback_gc() {
    let env = Env::new(1);
    let home = env.dir.join("home");
    fs::write(home.join(".zshrc"), "mine").unwrap();

    let first = manifest(&format!(
        r#"{{
          ".zshrc": {{ "type": "symlink", "target": "/nix/store/{ZSHRC}" }},
          ".config/app/conf": {{ "type": "text", "text": "bin=/nix/store/{HELLO}/bin/hello" }},
          "Apps": {{ "type": "symlink", "target": "@profile@/bin" }}
        }}"#
    ));
    let (store, profiles) = run(&env, &first);
    drop(store);

    assert_eq!(
        fs::read_to_string(home.join(".zshrc.optstore-backup")).unwrap(),
        "mine"
    );
    assert_eq!(
        fs::read_to_string(home.join(".zshrc")).unwrap(),
        format!("PATH={}/{HELLO}/bin", env.store)
    );
    assert_eq!(
        fs::read_to_string(home.join(".config/app/conf")).unwrap(),
        format!("bin={}/{HELLO}/bin/hello", env.store)
    );
    assert_eq!(
        fs::read_to_string(home.join("Apps/hello")).unwrap(),
        "echo hi"
    );
    assert_eq!(profiles.current(), Some(1));

    let second = manifest(&format!(
        r#"{{ ".zshrc": {{ "type": "symlink", "target": "/nix/store/{ZSHRC}" }} }}"#
    ));
    let (store, profiles) = run(&env, &second);
    assert!(!home.join(".config/app/conf").exists());
    assert!(fs::symlink_metadata(home.join("Apps")).is_err());
    assert_eq!(profiles.current(), Some(2));
    drop(store);

    let (store, profiles) = run(&env, &second);
    assert_eq!(
        profiles.current(),
        Some(2),
        "identical apply reuses generation"
    );
    drop(store);

    let prev = profiles.previous().unwrap();
    assert_eq!(prev, 1);
    let mut opts = options(&env);
    opts.mode = Mode::Reactivate(prev);
    let old = Manifest::parse(profiles.manifest(prev).unwrap()).unwrap();
    let (store, profiles) = run_with(&env, &old, &opts);
    assert_eq!(profiles.current(), Some(1));
    assert!(
        home.join(".config/app/conf").exists(),
        "rollback restores files"
    );

    let stray = StorePath::parse(LIB_A).unwrap();
    store
        .put_generated(&stray, "", "unused", "unused", false)
        .unwrap();
    let live = profiles.prune(1).unwrap();
    let gc = store.gc(&live).unwrap();
    assert_eq!((gc.removed, gc.kept), (1, 2));
    assert!(!store.present(&stray));
    assert!(store.present(&StorePath::parse(HELLO).unwrap()));
}

fn token(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u64).to_le_bytes());
    out.extend_from_slice(b);
    out.resize(out.len() + (8 - b.len() % 8) % 8, 0);
}

fn single_file_nar(contents: &[u8]) -> (Vec<u8>, String) {
    let mut nar = Vec::new();
    for t in [
        &b"nix-archive-1"[..],
        b"(",
        b"type",
        b"directory",
        b"entry",
        b"(",
        b"name",
        b"data",
        b"node",
        b"(",
        b"type",
        b"regular",
        b"contents",
        contents,
        b")",
        b")",
        b")",
    ] {
        token(&mut nar, t);
    }
    let hash = format!("sha256:{}", nixbase32::encode(&Sha256::digest(&nar)));
    (nar, hash)
}

#[test]
fn install_rewrites_verifies_and_dedups() {
    let env = Env::new(2);
    let store = Store::open(&env.store).unwrap();
    let (nar, hash) = single_file_nar(b"prefix=/nix/store/x shared payload");

    let (a, b) = (
        StorePath::parse(LIB_A).unwrap(),
        StorePath::parse(LIB_B).unwrap(),
    );
    let len = nar.len() as u64;
    assert!(
        store
            .install_nar(&a, &nar[..], len, "sha256:bad", &[])
            .is_err()
    );
    assert!(!store.present(&a));

    store.install_nar(&a, &nar[..], len, &hash, &[]).unwrap();
    let stats = store.install_nar(&b, &nar[..], len, &hash, &[]).unwrap();
    assert!(stats.deduped_bytes > 0);

    let (fa, fb) = (store.path(&a).join("data"), store.path(&b).join("data"));
    assert_eq!(
        fs::read_to_string(&fa).unwrap(),
        format!("prefix={}/x shared payload", env.store)
    );
    assert_eq!(
        fs::metadata(&fa).unwrap().ino(),
        fs::metadata(&fb).unwrap().ino()
    );

    assert_eq!(store.gc(std::slice::from_ref(&b)).unwrap().removed, 1);
    assert_eq!(
        fs::read_to_string(&fb).unwrap(),
        format!("prefix={}/x shared payload", env.store)
    );
}

#[test]
fn shell_hooks_dry_run_and_uninstall() {
    let env = Env::new(3);
    let home = env.dir.join("home");
    let state = env.dir.join("state");
    fs::write(home.join(".zshenv"), "mine").unwrap();
    let m = manifest_with(
        r#"{ ".zshenv": { "type": "text", "text": "hm" } }"#,
        &format!(
            r#"{{ ".zshenv": "PATH=@profile@/bin:/nix/store/{HELLO}/bin", ".zshrc": "unhooked" }}"#
        ),
    );

    let mut dry = options(&env);
    dry.mode = Mode::DryRun;
    drop(run_with(&env, &m, &dry));
    assert_eq!(fs::read_to_string(home.join(".zshenv")).unwrap(), "mine");
    assert!(!state.join("etc").exists());
    assert!(!state.join("current").exists());

    drop(run(&env, &m));
    let etc = state.join("etc/zshenv");
    assert_eq!(
        fs::read_to_string(home.join(".zshenv")).unwrap(),
        format!(". '{}'\nhm", etc.display())
    );
    assert_eq!(
        fs::read_to_string(&etc).unwrap(),
        format!(
            "PATH={}/bin:{}/{HELLO}/bin",
            state.join("current").display(),
            env.store
        )
    );
    assert!(state.join("etc/zshrc").exists());
    assert!(!home.join(".zshrc").exists());

    apply::uninstall(&state, &home, false).unwrap();
    assert_eq!(fs::read_to_string(home.join(".zshenv")).unwrap(), "mine");
    assert!(!state.exists());
}

#[test]
fn copy_entries_clone_and_track_source() {
    let env = Env::new(4);
    let home = env.dir.join("home");
    let m = manifest(r#"{ "Apps": { "type": "copy", "target": "@profile@/bin" } }"#);
    drop(run(&env, &m));
    let copied = home.join("Apps/hello");
    assert!(!fs::symlink_metadata(&copied).unwrap().is_symlink());
    assert_eq!(fs::read_to_string(&copied).unwrap(), "echo hi");
    let before = fs::metadata(&copied).unwrap().ino();

    drop(run(&env, &m));
    assert_eq!(
        fs::metadata(&copied).unwrap().ino(),
        before,
        "unchanged copy is kept"
    );

    drop(run(&env, &manifest("{}")));
    assert!(fs::symlink_metadata(home.join("Apps")).is_err());
}
