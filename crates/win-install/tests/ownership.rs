//! Ordinary-user fixture only; the caller creates V1 with Inno and uninstalls V3.
#![cfg(all(windows, ref_setup_fixture))]

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;

use ref_win_install::{Decision, Digest, Identity, PackageSpec, Scope, classify, lock, package, txn};
use sha2::{Digest as _, Sha256};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows_sys::Win32::System::Registry::*;

const TARGET: &str = if cfg!(target_arch = "aarch64") {
    "aarch64-pc-windows-msvc"
} else {
    "x86_64-pc-windows-msvc"
};

fn fixture_path() -> (u32, Vec<u8>) {
    let mut kind = 0;
    let mut data = vec![0u8; 65536];
    let mut len = data.len() as u32;
    let key = windows_sys::w!("Software\\GDNDZZK.ref.Test\\Environment");
    let amount = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key, windows_sys::w!("Path"),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            &mut kind, data.as_mut_ptr().cast(), &mut len)
    };
    assert_eq!(amount, 0);
    data.truncate(len as usize);
    (kind, data)
}

fn archive(root: &Path, n: u64) -> (File, PackageSpec) {
    let tag = format!("v0.0.{n}");
    let archive_name = format!("ref-all-{tag}-{TARGET}.zip");
    let file = File::options().read(true).share_mode(FILE_SHARE_READ)
        .open(root.join(&archive_name)).unwrap();
    let mut hash = Sha256::new();
    io::copy(&mut &file, &mut hash).unwrap();
    let spec = PackageSpec {
        archive_sha256: Digest(hash.finalize().into()), tag, archive_name,
        display_version: format!("0.0.{n}"), target: TARGET.into(),
    };
    (file, spec)
}

fn assert_generation(owner: &Identity, root: &Path, n: u64, original_path: &(u32, Vec<u8>)) {
    let (zip, spec) = archive(root, n);
    let package = package::inspect(&zip, &spec).unwrap();
    // current_version also checks the existing key, not just the state file.
    assert_eq!(txn::current_version(owner).unwrap(), spec.display_version);
    let mut snapshots = Vec::new();
    for i in 0..=1 {
        let mut slot = File::open(owner.app.join(format!(".ref-setup/owner.{i}"))).unwrap();
        let mut header = [0; 48];
        slot.read_exact(&mut header).unwrap();
        assert_eq!(&header[..8], b"REFOWN01");
        assert_eq!(header[24..40], owner.install_id.0);
        let seq = u64::from_le_bytes(header[16..24].try_into().unwrap());
        let len = u32::from_le_bytes(header[40..44].try_into().unwrap()) as usize;
        assert!(len <= 16 * 1024 * 1024 - 80);
        let mut body = vec![0; len];
        slot.read_exact(&mut body).unwrap();
        let mut checksum = [0; 32];
        slot.read_exact(&mut checksum).unwrap();
        assert_eq!(Sha256::new().chain_update(header).chain_update(&body).finalize()[..], checksum);
        let state: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(state["seq"], seq);
        snapshots.push((seq, state));
    }
    let (_, state) = snapshots.into_iter().max_by_key(|(seq, _)| *seq).unwrap();
    assert_eq!(state["phase"], "Ready");
    assert_eq!(state["current"]["generation"], n);
    assert_eq!(state["current"]["spec"], serde_json::to_value(&spec).unwrap());
    let items = state["current"]["items"].as_object().unwrap();
    assert_eq!(items.len(), package.files.len() + package.dirs.len());
    for file in &package.files {
        let item = &items[file.path.as_str()]["File"];
        assert_eq!(item["bytes"], file.bytes);
        assert_eq!(item["sha256"], file.sha256.to_string());
        let bytes = fs::read(owner.app.join(file.path.as_str())).unwrap();
        assert_eq!(Sha256::digest(bytes)[..], file.sha256.0);
    }
    for dir in &package.dirs {
        assert!(items[dir.as_str()]["Dir"].is_object());
        assert!(owner.app.join(dir.as_str()).is_dir());
    }
    assert!(!items.contains_key("docs/mine.txt"));
    assert_eq!(owner.app.join("docs/new.txt").try_exists().unwrap(), n == 2);
    assert_eq!(fs::read(owner.app.join("docs/mine.txt")).unwrap(), b"personal");
    assert_eq!(&fixture_path(), original_path);
}

#[test]
fn managed_three_generations() {
    use std::io::Seek;
    let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
    assert!(root.is_absolute() && root.parent().is_some());
    let app = root.join("generations").join("ref");
    let Scope::Managed(owner) = classify(&app, TARGET) else { panic!("expected fixture V1") };
    let original_path = fixture_path();
    assert_generation(&owner, root, 1, &original_path);
    let mut installation = lock(&owner, false).unwrap();
    assert!(lock(&owner, false).is_err());
    installation.exclusive_run().unwrap();
    for version in [2, 3] {
        let (mut source, spec) = archive(root, version);
        let download = |source: &mut File| {
            source.rewind().unwrap();
            let mut work = txn::begin(&installation, &spec).unwrap();
            assert_eq!(work.generation, version - 1);
            assert!(!work.cached);
            io::copy(source, &mut work.archive).unwrap();
            work
        };
        if version == 2 {
            // Hold the last retractable EXE so that at least the server has moved.
            // No fault-injection API or production configuration is involved.
            let work = download(&mut source);
            let id = work.tx_id;
            txn::prepare(&installation, work).unwrap();
            let held = File::options().read(true).share_mode(FILE_SHARE_READ)
                .open(app.join("ref.exe")).unwrap();
            let result = txn::apply(&installation, id);
            drop(held);
            if let Ok(outcome) = result {
                assert_eq!(outcome.decision, Decision::RolledBack);
            }
            for _ in 0..2 {
                let outcome = txn::recover(&installation).unwrap();
                assert_eq!((outcome.tx_id, outcome.decision), (id, Decision::RolledBack));
                assert_generation(&owner, root, 1, &original_path);
            }
        }
        txn::cache(&installation, download(&mut source)).unwrap();
        let cached = txn::begin(&installation, &spec).unwrap();
        assert!(cached.cached);
        let tx = cached.tx_id;
        txn::prepare(&installation, cached).unwrap();
        txn::validate(&installation, tx, version - 1, spec.archive_sha256).unwrap();
        let outcome = txn::apply(&installation, tx).unwrap();
        assert_eq!((outcome.tx_id, outcome.decision), (tx, Decision::Committed));
        assert_generation(&owner, root, version, &original_path);
    }
}
