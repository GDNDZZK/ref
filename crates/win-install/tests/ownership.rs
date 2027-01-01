//! Ordinary-user fixture only; the caller creates V1 with Inno and uninstalls V3.
#![cfg(all(windows, ref_setup_fixture))]

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use ref_win_install::{
    Decision, Digest, ErrorKind, Identity, PackageSpec, Scope, classify, lock, package, txn,
};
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
        RegGetValueW(
            HKEY_CURRENT_USER,
            key,
            windows_sys::w!("Path"),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut len,
        )
    };
    assert_eq!(amount, 0);
    data.truncate(len as usize);
    (kind, data)
}

fn archive(root: &Path, n: u64) -> (File, PackageSpec) {
    let tag = format!("v0.0.{n}");
    let archive_name = format!("ref-all-{tag}-{TARGET}.zip");
    let file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(root.join(&archive_name))
        .unwrap();
    let mut hash = Sha256::new();
    io::copy(&mut &file, &mut hash).unwrap();
    let spec = PackageSpec {
        archive_sha256: Digest(hash.finalize().into()),
        tag,
        archive_name,
        display_version: format!("0.0.{n}"),
        target: TARGET.into(),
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
        assert_eq!(
            Sha256::new()
                .chain_update(header)
                .chain_update(&body)
                .finalize()[..],
            checksum
        );
        let state: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(state["seq"], seq);
        snapshots.push((seq, state));
    }
    let (_, state) = snapshots.into_iter().max_by_key(|(seq, _)| *seq).unwrap();
    assert_eq!(state["phase"], "Ready");
    assert!(state["garbage"].is_null() && state["pending"].is_null());
    assert_eq!(state["entryOpen"], false);
    assert_eq!(state["current"]["generation"], n);
    assert_eq!(
        state["current"]["spec"],
        serde_json::to_value(&spec).unwrap()
    );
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
    assert_eq!(
        fs::read(owner.app.join("docs/mine.txt")).unwrap(),
        b"personal"
    );
    assert_eq!(&fixture_path(), original_path);
}

#[test]
fn managed_three_generations() {
    let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
    assert!(root.is_absolute() && root.parent().is_some());
    let app = root.join("generations").join("ref");
    let Scope::Managed(owner) = classify(&app, TARGET) else {
        panic!("expected fixture V1")
    };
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
            // A real deny-delete handle must fail before the first backup.
            let work = download(&mut source);
            let id = work.tx_id;
            txn::prepare(&installation, work).unwrap();
            let held = File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(app.join("ref.exe"))
                .unwrap();
            let result = txn::apply(&installation, id);
            drop(held);
            assert_eq!(result.unwrap_err().kind, ErrorKind::Busy);
            for _ in 0..2 {
                let outcome = txn::recover(&installation).unwrap();
                assert_eq!((outcome.tx_id, outcome.decision), (id, Decision::Cancelled));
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

fn fixture_root() -> &'static Path {
    let root = Path::new(env!("REF_SETUP_FIXTURE_ROOT"));
    assert!(root.is_absolute() && root.parent().is_some());
    root
}

fn fixture(case: &str) -> Identity {
    let app = fixture_root().join(case).join("ref");
    let Scope::Managed(owner) = classify(&app, TARGET) else {
        panic!("missing fixture")
    };
    assert_generation(&owner, fixture_root(), 1, &fixture_path());
    owner
}

fn control(owner: &Identity) -> PathBuf {
    owner.app.join(".ref-setup")
}

fn slots(owner: &Identity) -> [Vec<u8>; 2] {
    [0, 1].map(|n| fs::read(control(owner).join(format!("owner.{n}"))).unwrap())
}

fn active(owner: &Identity) -> (usize, serde_json::Value) {
    let raw = slots(owner);
    let seq = |i: usize| u64::from_le_bytes(raw[i][16..24].try_into().unwrap());
    assert_eq!(seq(0).abs_diff(seq(1)), 1);
    let n = usize::from(seq(1) > seq(0));
    let frame = &raw[n];
    let end = 48 + u32::from_le_bytes(frame[40..44].try_into().unwrap()) as usize;
    assert_eq!(frame[end..end + 32], Sha256::digest(&frame[..end])[..]);
    let state: serde_json::Value = serde_json::from_slice(&frame[48..end]).unwrap();
    assert_eq!(state["seq"], seq(n));
    assert_eq!(state["installId"], owner.install_id.to_string());
    (n, state)
}

fn tx_dir(owner: &Identity, state: &serde_json::Value) -> PathBuf {
    let id = state["pending"]["txId"]
        .as_str()
        .or_else(|| state["last"]["txId"].as_str())
        .unwrap();
    let id: ref_win_install::Id = id.parse().unwrap();
    control(owner).join("work").join(id.to_string())
}

fn overwrite(path: &Path, data: &[u8]) {
    let mut file = File::options().write(true).open(path).unwrap();
    assert_eq!(file.metadata().unwrap().len(), data.len() as u64);
    file.write_all(data).unwrap();
    file.sync_all().unwrap();
    drop(file);
    assert_eq!(fs::read(path).unwrap(), data);
}

fn maintenance(owner: &Identity, cmd: &str, code: i32) {
    // Recheck identity, tools and anchors, not just a test-controlled path.
    drop(lock(owner, true).unwrap());
    let out = Command::new(control(owner).join("ref-maint.exe"))
        .arg(cmd)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(code));
    let line = std::str::from_utf8(&out.stdout).unwrap();
    assert!(line.contains(&format!("cmd={cmd} code={code} ")));
    assert!(line.contains(&format!(" id={} ", owner.install_id)));
}

// The fixture child never gets a caller-defined path or a transaction decision.
#[test]
#[ignore = "only the fault driver owns the inherited pipes"]
fn interrupt_child() {
    let mut command = [0; 2];
    io::stdin().read_exact(&mut command).unwrap();
    let case = match command[0] {
        0 => "lost_latest",
        1 => "decision_reentry",
        2 => "rollback_positions",
        3 => "work_residue",
        _ => panic!("unknown case"),
    };
    if command[1] == 1 {
        let app = fixture_root().join(case).join("ref");
        let bytes = fs::read(app.join(".ref-setup/identity.json")).unwrap();
        let owner: Identity = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(owner.app, app);
        txn::recover(&lock(&owner, true).unwrap()).unwrap();
        return;
    }
    let owner = fixture(case);
    let root = lock(&owner, true).unwrap();
    let (mut zip, spec) = archive(fixture_root(), 2);
    zip.rewind().unwrap();
    let mut work = txn::begin(&root, &spec).unwrap();
    let id = work.tx_id;
    io::copy(&mut zip, &mut work.archive).unwrap();
    txn::prepare(&root, work).unwrap();
    let result = txn::apply(&root, id);
    if command[1] == 2 {
        assert_eq!(result.unwrap_err().kind, ErrorKind::Busy);
    } else {
        result.unwrap();
    }
}

struct Driver {
    child: Child,
    events: BufReader<std::process::ChildStdout>,
}

impl Driver {
    fn start(case: u8, recover: bool) -> Self {
        Self::spawn(case, u8::from(recover))
    }

    fn spawn(case: u8, mode: u8) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "interrupt_child", "--ignored", "--nocapture"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&[case, mode])
            .unwrap();
        let events = BufReader::new(child.stdout.take().unwrap());
        Self { child, events }
    }

    fn pause(&mut self, event: &str, mut nth: usize) -> usize {
        loop {
            let mut line = String::new();
            assert_ne!(
                self.events.read_line(&mut line).unwrap(),
                0,
                "child missed {event}"
            );
            let Some(data) = line.trim().strip_prefix("BOUNDARY ") else {
                continue;
            };
            let (name, index) = data.split_once(' ').unwrap();
            if event == name {
                if nth == 0 {
                    return index.parse().unwrap();
                }
                nth -= 1;
            }
            self.resume();
        }
    }

    fn resume(&mut self) {
        self.child.stdin.as_mut().unwrap().write_all(b"+").unwrap();
    }

    fn interrupt(mut self) {
        self.child.kill().unwrap();
        assert!(!self.child.wait().unwrap().success());
    }
}

fn restored(owner: &Identity, decision: Decision, generation: u64, path: &(u32, Vec<u8>)) {
    let root = lock(owner, true).unwrap();
    let first = txn::recover(&root).unwrap();
    assert_eq!(first.decision, decision);
    assert_generation(owner, fixture_root(), generation, path);
    assert_eq!(
        fs::read_dir(control(owner).join("work")).unwrap().count(),
        0
    );
    let before = slots(owner);
    assert_eq!(txn::recover(&root).unwrap(), first);
    assert_eq!(before, slots(owner));
}

#[test]
fn lost_latest() {
    let owner = fixture("lost_latest");
    let path = fixture_path();
    let mut child = Driver::start(0, false);
    let index = child.pause("backup", 0);
    let (n, state) = active(&owner);
    assert_eq!(state["phase"], "Prepared");
    let backup = tx_dir(&owner, &state).join(format!("old/{index}"));
    let old = fs::read(&backup).unwrap();
    let name = state["pending"]["ops"][index]["path"].as_str().unwrap();
    assert_eq!(name, "ref-server.exe");
    assert!(!owner.app.join(name).try_exists().unwrap());
    child.interrupt();
    let slot = control(&owner).join(format!("owner.{n}"));
    let original = fs::read(&slot).unwrap();
    let mut damaged = original.clone();
    damaged[48] ^= 1;
    overwrite(&slot, &damaged);
    let evidence = slots(&owner);
    for cmd in ["recover", "recover", "check", "remove-plan"] {
        maintenance(&owner, cmd, 19);
        assert_eq!(evidence, slots(&owner));
        assert_eq!(fs::read(&backup).unwrap(), old);
        assert_eq!(fixture_path(), path);
    }
    assert!(matches!(classify(&owner.app, TARGET), Scope::Blocked(_)));
    overwrite(&slot, &original);
    restored(&owner, Decision::RolledBack, 1, &path);
}

fn display(value: &str) {
    let key = windows_sys::w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\GDNDZZK.ref.Test_is1"
    );
    let mut handle = std::ptr::null_mut();
    let bytes: Vec<_> = value.encode_utf16().chain([0]).collect();
    unsafe {
        assert_eq!(
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                key,
                0,
                KEY_SET_VALUE | KEY_WOW64_64KEY,
                &mut handle
            ),
            0
        );
        assert_eq!(
            RegSetValueExW(
                handle,
                windows_sys::w!("DisplayVersion"),
                0,
                REG_SZ,
                bytes.as_ptr().cast(),
                (bytes.len() * 2) as u32
            ),
            0
        );
        assert_eq!(RegFlushKey(handle), 0);
        assert_eq!(RegCloseKey(handle), 0);
    }
}

#[test]
fn decision_reentry() {
    let owner = fixture("decision_reentry");
    let path = fixture_path();
    let mut child = Driver::start(1, false);
    child.pause("ready", 0);
    let (_, state) = active(&owner);
    assert_eq!(state["phase"], "Ready");
    assert_eq!(state["last"]["decision"], "Committed");
    assert!(state["garbage"]["Switch"].is_object());
    let dir = tx_dir(&owner, &state);
    let mut backups: Vec<_> = fs::read_dir(dir.join("old"))
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    backups.sort();
    assert!(backups.len() >= 2);
    child.interrupt();
    let originals: Vec<_> = backups.iter().map(|p| fs::read(p).unwrap()).collect();
    let before = slots(&owner);
    let reject = || {
        let (_, spec) = archive(fixture_root(), 3);
        let root = lock(&owner, true).unwrap();
        assert!(txn::recover(&root).is_err());
        assert!(txn::collect(&root).is_err());
        assert!(txn::begin(&root, &spec).is_err());
        drop(root);
        let status = Command::new(control(&owner).join("ref-maint.exe"))
            .arg("remove-plan")
            .output()
            .unwrap();
        assert!(matches!(status.status.code(), Some(14 | 17 | 19)));
        assert_eq!(before, slots(&owner));
        assert_eq!(fixture_path(), path);
        for (file, bytes) in backups.iter().zip(&originals).skip(1) {
            assert_eq!(&fs::read(file).unwrap(), bytes);
        }
    };
    let saved = fixture_root().join("decision_reentry/saved");
    for (name, replace) in [("ref-server.exe", true), ("Qt6Core.dll", false)] {
        let target = owner.app.join(name);
        fs::rename(&target, &saved).unwrap();
        if replace {
            fs::copy(&saved, &target).unwrap();
        }
        reject();
        if replace {
            fs::remove_file(&target).unwrap();
        }
        fs::rename(&saved, &target).unwrap();
    }
    let mut bad = originals[0].clone();
    bad[0] ^= 1;
    overwrite(&backups[0], &bad);
    reject();
    overwrite(&backups[0], &originals[0]);
    display("unrelated");
    reject();
    display("0.0.1");
    maintenance(&owner, "check", 0);
    assert_eq!(slots(&owner), before);
    assert!(txn::collect(&lock(&owner, true).unwrap()).is_err());
    restored(&owner, Decision::Committed, 2, &path);
}

#[test]
fn rollback_positions() {
    let owner = fixture("rollback_positions");
    let path = fixture_path();
    let mut child = Driver::spawn(2, 2);
    let index = child.pause("backup", 0);
    let (_, state) = active(&owner);
    let dir = tx_dir(&owner, &state);
    let held = |p: &Path| {
        File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(p)
            .unwrap()
    };
    let last = held(&owner.app.join("ref.exe"));
    let backup = held(&dir.join(format!("old/{index}")));
    child.resume();
    // The second backup can succeed, but the held entry forces a real reverse pass.
    child.pause("restore", 0);
    child.resume();
    assert!(child.child.wait().unwrap().success());
    assert_eq!(active(&owner).1["phase"], "Prepared");
    drop((backup, last));
    restored(&owner, Decision::RolledBack, 1, &path);
    let ops = state["pending"]["ops"].as_array().unwrap();
    let backups = ops
        .iter()
        .filter(|op| !op["before"]["File"].is_null())
        .count();
    let publishes = ops.iter().filter(|op| !op["after"].is_null()).count();
    for (event, count) in [
        ("prepared", 1),
        ("backup", backups),
        ("publish", publishes),
        ("display", 1),
    ] {
        for i in 0..count {
            let mut child = Driver::start(2, false);
            child.pause(event, i);
            assert_eq!(active(&owner).1["phase"], "Prepared");
            child.interrupt();
            if event == "display" {
                for (reverse, n) in [("unpublish", publishes), ("restore", backups)] {
                    for _ in 0..n {
                        let mut child = Driver::start(2, true);
                        child.pause(reverse, 0);
                        child.interrupt();
                    }
                }
            }
            restored(&owner, Decision::RolledBack, 1, &path);
        }
    }
}

#[test]
fn work_residue() {
    let owner = fixture("work_residue");
    let path = fixture_path();
    let (_, spec) = archive(fixture_root(), 2);
    let root = lock(&owner, true).unwrap();
    let download = || {
        let (mut zip, _) = archive(fixture_root(), 2);
        zip.rewind().unwrap();
        let mut work = txn::begin(&root, &spec).unwrap();
        assert!(!work.cached);
        io::copy(&mut zip, &mut work.archive).unwrap();
        work
    };
    let server = owner.app.join("ref-server.exe");
    let permissions = fs::metadata(&server).unwrap().permissions();
    let mut readonly = permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&server, readonly.clone()).unwrap();
    let work = download();
    assert_eq!(
        txn::prepare(&root, work).unwrap_err().kind,
        ErrorKind::Conflict
    );
    assert_eq!(active(&owner).1["phase"], "Ready");
    fs::set_permissions(&server, permissions.clone()).unwrap();
    let work = download();
    let cache_id = work.tx_id;
    let cache = control(&owner).join("work").join(cache_id.to_string());
    txn::cache(&root, work).unwrap();
    // Staging a cached workspace uses a separate tx dir and never mutates Ready/cache.
    fs::set_permissions(&server, readonly).unwrap();
    let cached = txn::begin(&root, &spec).unwrap();
    assert!(cached.cached);
    assert_ne!(cached.tx_id, cache_id);
    assert_eq!(
        txn::prepare(&root, cached).unwrap_err().kind,
        ErrorKind::Conflict
    );
    fs::set_permissions(&server, permissions).unwrap();
    let cached = txn::begin(&root, &spec).unwrap();
    assert!(cached.cached);
    txn::discard(&root, cached).unwrap();
    let ready = slots(&owner);
    fs::remove_file(cache.join("package.zip")).unwrap();
    assert!(txn::begin(&root, &spec).is_err());
    assert_eq!(ready, slots(&owner));
    assert!(matches!(classify(&owner.app, TARGET), Scope::Managed(_)));
    let (_, different) = archive(fixture_root(), 3);
    let work = txn::begin(&root, &different).unwrap();
    assert!(!cache.try_exists().unwrap());
    txn::discard(&root, work).unwrap();
    let mut work = txn::begin(&root, &spec).unwrap();
    work.archive.write_all(b"partial").unwrap();
    txn::discard(&root, work).unwrap();
    assert_eq!(active(&owner).1["phase"], "Ready");
    // Dropping an unpublished download never locks out startup or future updates.
    let mut lost = txn::begin(&root, &spec).unwrap();
    lost.archive.write_all(b"partial").unwrap();
    lost.archive.sync_all().unwrap();
    let dir = control(&owner).join("work").join(lost.tx_id.to_string());
    drop((lost, root));
    assert_eq!(active(&owner).1["phase"], "Ready");
    assert!(matches!(classify(&owner.app, TARGET), Scope::Managed(_)));
    assert_eq!(fs::read(dir.join("package.zip")).unwrap(), b"partial");
    fs::remove_dir_all(&dir).unwrap();
    // Killing a child mid-stage before publish leaves Ready unchanged and app runnable.
    let mut child = Driver::start(3, false);
    let _index = child.pause("stage", 0);
    let (_, state) = active(&owner);
    assert_eq!(state["phase"], "Ready");
    assert!(state["pending"].is_null());
    child.interrupt();
    assert!(matches!(classify(&owner.app, TARGET), Scope::Managed(_)));
    for entry in fs::read_dir(control(&owner).join("work")).unwrap() {
        fs::remove_dir_all(entry.unwrap().path()).unwrap();
    }
    assert_generation(&owner, fixture_root(), 1, &path);
}
