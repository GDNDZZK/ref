use super::*;
use image::{DynamicImage, ImageFormat};
use rusqlite::Connection;
use std::fs as disk;
use std::io::{Cursor, Write};

fn sample(format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(2, 2).write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

pub(crate) fn picture() -> ImageData {
    ImageData::new("image/png", STANDARD.encode(sample(ImageFormat::Png)))
}

fn input(bytes: &[u8]) -> ImageData {
    ImageData::new(mime_of(bytes).unwrap(), STANDARD.encode(bytes))
}

pub(crate) fn same_size_pair(depot: &Depot) -> [ImageData; 2] {
    let mut bytes = sample(ImageFormat::Jpeg);
    let app1 = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
    bytes.splice(2..2, *app1);
    [1, 2].map(|value| {
        bytes[30] = value;
        let stub = depot.publish(input(&bytes)).unwrap();
        let key = Key::parse(&stub).unwrap().unwrap();
        assert!(depot.read(&key).unwrap() == bytes);
        stub
    })
}

fn fixture() -> (PathBuf, Store) {
    let dir = std::env::temp_dir().join(format!("ref 图片 (#%)-{}", crate::util::random_hex(16)));
    let store = Store::new(dir.clone());
    (dir, store)
}

fn publish(depot: &Depot, img: ImageData) -> Key {
    Key::parse(&depot.publish(img).unwrap()).unwrap().unwrap()
}

pub(crate) fn cold(dir: &Path, time: i64) -> Arc<Depot> {
    let db = Connection::open(dir.join("ref.db")).unwrap();
    match gc::open_at(dir, &db, true, time).unwrap() {
        Opened::Shared { depot: Some(depot), .. } => depot,
        _ => panic!("cold depot unavailable"),
    }
}

fn writable(path: &Path) {
    let mut p = path.metadata().unwrap().permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.set_mode(0o600);
    }
    #[cfg(windows)]
    p.set_readonly(false);
    disk::set_permissions(path, p).unwrap();
}

fn replace(path: &Path, bytes: &[u8]) {
    let old = path.metadata().unwrap().permissions();
    writable(path);
    disk::write(path, bytes).unwrap();
    disk::set_permissions(path, old).unwrap();
}

#[test]
fn shard_mapping_2_2_60() {
    let tail = "0123456789".repeat(6);
    let key = Key {
        hex: format!("abcd{tail}"),
        mime: "image/png".into(),
        size: 1,
    };
    let root = Path::new("attachments");
    let leaf = format!("{tail}.png");
    assert_eq!(key.path(root), root.join("ab").join("cd").join(&leaf));
    assert_eq!(key.stub().id, Some(format!("blob:v1:abcd{tail}")));
    assert_eq!(digest_from_parts("ab", "cd", &leaf), Some(key.hex));
    for (a, b, name) in [
        ("Ab", "cd", leaf.clone()), ("ab", "c", leaf.clone()),
        ("ab", "cd", format!("x/{leaf}")), ("ab", "cd", format!("{tail}.PNG")),
        ("ab", "cd", format!("{leaf}.png")), ("ab", "cd", format!("a{leaf}")),
        ("..", "cd", leaf.clone()), ("ab", "cd", format!("{tail}.jpeg")),
    ] {
        assert!(digest_from_parts(a, b, &name).is_none());
    }
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    assert!(matches!(fs::shard(&depot.root, "ab", "cd", false), Err(Missing)));
    assert!(!depot.root.path.join("ab").exists());
    for b in ["cd", "ef", "cd"] {
        fs::shard(&depot.root, "ab", b, true).unwrap();
    }
    assert_eq!(depot.root.path.join("ab").read_dir().unwrap().count(), 2);
    drop(depot);
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn roundtrip_and_dedup() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    for (mime, _, format) in FORMATS {
        let bytes = sample(format);
        let mut img = input(&bytes);
        img.mime = mime.to_uppercase();
        img.id = Some("../../never-used".into());
        img.size = Some(0);
        let key = publish(&depot, img);
        assert_eq!(key.mime(), mime);
        assert_eq!(key.size, bytes.len() as u64);
        assert_eq!(key.hex, digest(&bytes));
        assert_eq!(publish(&depot, input(&bytes)), key);
        assert_eq!(depot.read(&key).unwrap(), bytes);
    }
    let mut animation = Vec::new();
    {
        let mut gif = gif::Encoder::new(&mut animation, 2, 2, &[0, 0, 0, 255, 255, 255]).unwrap();
        for color in [0, 1] {
            gif.write_frame(&gif::Frame::from_indexed_pixels(2, 2, vec![color; 4], None)).unwrap();
        }
    }
    let key = publish(&depot, input(&animation));
    assert_eq!(depot.read(&key).unwrap(), animation);
    drop(depot);
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn reject_forged_or_oversized() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let key = publish(&depot, picture());
    assert_eq!(depot.publish(key.stub()), Err(Invalid));
    for id in [
        "m:0:0".into(),
        format!("blob:v2:{}", key.hex),
        format!("{PREFIX}{}", "A".repeat(64)),
    ] {
        let mut img = key.stub();
        img.id = Some(id);
        assert_eq!(Key::parse(&img), Err(Damaged));
    }
    for data in ["", "!!!=", "Zg", "Zg= ", "data:image/png;base64,Zg==", "Zm9v"] {
        assert_eq!(depot.publish(ImageData::new("image/png", data)), Err(Invalid));
    }
    let mut wrong = picture();
    wrong.mime = "image/jpeg".into();
    assert_eq!(depot.publish(wrong), Err(Invalid));
    let mut huge = Vec::new();
    {
        let mut gif = gif::Encoder::new(&mut huge, 8192, 8192, &[0; 6]).unwrap();
        gif.write_frame(&gif::Frame::from_indexed_pixels(1, 1, vec![0], None)).unwrap();
    }
    assert_eq!(depot.publish(input(&huge)), Err(Limit));
    assert_eq!(ingest(store.clone(), vec![picture(); MAX_IMAGES + 1]).await, Err(Limit.message()));
    let mut large = ImageData::new("image/png", "A".repeat(MAX_BYTES.div_ceil(3) * 4));
    assert_eq!(encoded_size(&large), Err(Limit));
    large.data.pop();
    large.data.push('=');
    assert_eq!(
        ingest(store.clone(), vec![large.clone(), large, picture()]).await,
        Err(Limit.message())
    );
    let name = Some("local name".to_owned());
    let images = vec![NamedImage { image: key.stub(), name: name.clone() }];
    let restored = restore(store.clone(), images).await.unwrap();
    assert_eq!(restored[0].name, name);
    assert_eq!(restored[0].image, picture());
    drop(depot);
    store.close().unwrap();
    let mut old = picture();
    old.id = Some("legacy".into());
    assert_eq!(resolve(store, old, false).await.unwrap(), picture());
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn uri_roundtrip_and_permissions() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let key = publish(&depot, picture());
    let url = depot.model_uri(&key, &Config::default(), "build").unwrap();
    assert!(url.starts_with("file:///") && url.contains("%20%28%23%25%29"));
    assert_eq!(reqwest::Url::parse(&url).unwrap().to_file_path().unwrap(),
        dunce::canonicalize(key.path(&depot.root.path)).unwrap());
    for action in ["deny", "ask"] {
        let cfg = Config {
            permission: ref_config::PermissionRules::from_value(&serde_json::json!({"read": action}))
                .0,
            ..Default::default()
        };
        assert!(depot.model_uri(&key, &cfg, "build").is_none());
    }
    assert!(file_uri(Path::new("relative")).is_none());
    #[cfg(windows)]
    {
        assert!(file_uri(Path::new(r"\\host\share\a.png")).is_none());
        assert_eq!(
            file_uri(Path::new(r"C:\Ref Data\a.png")).as_deref(),
            Some("file:///C:/Ref%20Data/a.png")
        );
    }
    drop(depot);
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn private_atomic_publish() {
    #[cfg(windows)] depot_probe::arm(); let (dir, store) = fixture();
    let depot = store.attachments().inspect_err(|_| { #[cfg(windows)] depot_probe::report(dir.join("ref.db").as_os_str() == store.path.as_os_str()); }).unwrap();
    let other = Store::new(dir.clone());
    let second = other.attachments().unwrap();
    let key = std::thread::scope(|scope| {
        let a = scope.spawn(|| publish(&depot, picture()));
        let b = publish(&second, picture());
        assert_eq!(a.join().unwrap(), b);
        b
    });
    let path = key.path(&depot.root.path);
    assert!(path.metadata().unwrap().permissions().readonly());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(path.metadata().unwrap().mode() & 0o7777, 0o400);
        for p in path.ancestors().skip(1).take(3) {
            assert_eq!(p.metadata().unwrap().mode() & 0o7777, 0o700);
        }
    }
    #[cfg(windows)]
    crate::update::check_private(&disk::File::open(&path).unwrap()).unwrap();
    let shard = fs::shard(&depot.root, &key.hex[..2], &key.hex[2..4], false).unwrap();
    assert!(shard.publish(&key.leaf(), b"replacement", || Ok(())).is_err());
    assert!(shard.stage("new", |file| {
        file.write_all(b"partial")?;
        Err(std::io::ErrorKind::StorageFull.into())
    }, || Ok(())).is_err());
    assert_eq!(path.parent().unwrap().read_dir().unwrap().count(), 1);
    assert_eq!(depot.read(&key).unwrap(), sample(ImageFormat::Png));
    disk::hard_link(&path, dir.join("alias")).unwrap();
    assert!(depot.read(&key).is_err());
    assert!(depot.publish(picture()).is_err());
    drop((shard, depot, second));
    other.close().unwrap();
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn publication_rechecks_after_sync() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let shard = fs::shard(&depot.root, "aa", "bb", true).unwrap();
    let marker = depot.root.path.join(".store-id");
    let saved = depot.root.path.join("saved");
    for step in 1..=4 {
        let calls = std::cell::Cell::new(0);
        let result = shard.publish("final", b"complete", || {
            calls.set(calls.get() + 1);
            if calls.get() == step {
                disk::rename(&marker, &saved).unwrap();
            }
            depot.check()
        });
        assert!(result.is_err());
        assert_eq!(shard.path.join("final").exists(), step == 4);
        disk::rename(&saved, &marker).unwrap();
    }
    assert!(shard.open("final").unwrap().read(8).unwrap() == b"complete");
    drop((depot, shard));
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn relative_parent_cannot_redirect_stage() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let shard = fs::shard(&depot.root, "aa", "bb", true).unwrap();
    shard.publish("final", b"complete", || {
        for path in shard.path.ancestors().take(4) {
            assert!(disk::rename(path, path.with_extension("moved")).is_err());
        }
        depot.check()
    }).unwrap();
    drop((shard, depot));
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn shard_no_follow_both_levels() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let key = publish(&depot, picture());
    let path = key.path(&depot.root.path);
    for parent in path.ancestors().skip(1).take(2) {
        let saved = dir.join("swap");
        disk::rename(parent, &saved).unwrap();
        assert_eq!(depot.read(&key), Err(Missing));
        assert!(!parent.exists());
        disk::write(parent, b"not a directory").unwrap();
        assert!(depot.publish(picture()).is_err());
        disk::remove_file(parent).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            symlink(&saved, parent).unwrap();
            assert!(depot.read(&key).is_err());
            assert!(depot.publish(picture()).is_err());
            disk::remove_file(parent).unwrap();
            disk::set_permissions(&saved, disk::Permissions::from_mode(0o750)).unwrap();
            disk::rename(&saved, parent).unwrap();
            assert!(depot.read(&key).is_err());
            disk::set_permissions(parent, disk::Permissions::from_mode(0o700)).unwrap();
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_dir(&saved, parent).is_ok() {
                assert!(depot.read(&key).is_err());
                assert!(depot.publish(picture()).is_err());
                disk::remove_dir(parent).unwrap();
            }
            disk::rename(&saved, parent).unwrap();
        }
    }
    drop(depot);
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_or_changed_object() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let source = dir.join("client.jpg");
    let mut bytes = sample(ImageFormat::Jpeg);
    // A small little-endian EXIF IFD with one orientation tag.
    let app1 = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
    bytes.splice(2..2, *app1);
    disk::write(&source, &bytes).unwrap();
    let original = input(&disk::read(&source).unwrap());
    let key = publish(&depot, original.clone());
    let db = Connection::open(&store.path).unwrap();
    for sid in ["one", "two"] {
        let m = crate::session::user_message(MessageSource::Human, "image".into(), vec![key.stub()]);
        db.execute(
            "INSERT INTO messages(session_id,seq,id,data) VALUES (?1,0,?2,?3)",
            rusqlite::params![sid, m.id, serde_json::to_string(&m).unwrap()],
        )
        .unwrap();
    }
    disk::write(&source, b"edited after sending").unwrap();
    disk::remove_file(source).unwrap();
    let path = key.path(&depot.root.path);
    assert_eq!(depot.read(&key).unwrap(), bytes);
    #[cfg(unix)]
    disk::File::open(&path).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    assert_eq!(depot.read(&key).unwrap(), bytes);
    writable(&path);
    assert!(depot.read(&key).is_err());
    disk::remove_file(&path).unwrap();
    assert_eq!(depot.read(&key), Err(Missing));
    assert!(depot.model_uri(&key, &Config::default(), "build").is_none());
    let mut changed = bytes.clone();
    changed[30] = 2; // only APP1 metadata, same length and dimensions
    assert_ne!(publish(&depot, input(&changed)), key);
    assert_eq!(depot.read(&key), Err(Missing));
    assert_eq!(publish(&depot, original.clone()), key);
    replace(&path, &changed);
    assert_eq!(depot.read(&key), Err(Damaged));
    for sid in ["one", "two"] {
        let messages = store.load_messages_range(sid, 0, 1).unwrap();
        let (_, img) = human_images(&messages[0]).next().unwrap();
        assert_eq!(Key::parse(img).unwrap().unwrap(), key);
    }
    db.execute("DELETE FROM messages", []).unwrap();
    drop(db);
    assert!(depot.model_uri(&key, &Config::default(), "build").is_none());
    assert_eq!(depot.publish(original), Err(Damaged));
    drop(depot);
    store.close().unwrap();
    drop(cold(&dir, 1));
    let reopened = cold(&dir, 900_000_000);
    assert_eq!(disk::read(&path).unwrap(), changed);
    replace(&path, &bytes);
    assert_eq!(reopened.read(&key).unwrap(), bytes);
    drop(reopened);
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn cold_sweep_preserves_roots() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let old = publish(&depot, picture());
    let spare = publish(&depot, input(&sample(ImageFormat::Gif)));
    let db = Connection::open(&store.path).unwrap();
    let message = crate::session::user_message(MessageSource::Human, "old".into(), vec![old.stub()]);
    db.execute(
        "INSERT INTO messages(session_id,seq,id,data) VALUES ('closed',0,'m',?)",
        [serde_json::to_string(&message).unwrap()],
    )
    .unwrap();
    store.close().unwrap();
    drop(cold(&dir, 1)); // outstanding worker lease still blocks cold collection
    assert!(!depot.root.path.join(".gc").exists());
    drop(depot);
    let week = 604_800_000;
    drop(cold(&dir, 2));
    let root = dir.join("attachments");
    assert!(root.join(".gc").join(&spare.hex).is_file());
    assert!(!root.join(".gc").join(&old.hex).exists());
    drop(cold(&dir, 2 + week - 1));
    assert!(spare.path(&root).exists());
    db.execute(
        "INSERT INTO messages(session_id,seq,id,data) VALUES ('closed',1,'bad','{')",
        [],
    )
    .unwrap();
    drop(cold(&dir, 2 + week));
    assert!(spare.path(&root).exists());
    db.execute("DELETE FROM messages WHERE id='bad'", []).unwrap();
    let depot = cold(&dir, 1); // clock rollback cannot expire the candidate
    let handoff = depot.root.child(".handoff", true).unwrap();
    let bad = "0".repeat(64);
    handoff.publish(&bad, b"{", || Ok(())).unwrap();
    drop((depot, handoff));
    let depot = cold(&dir, 2 + week);
    assert!(spare.path(&root).exists());
    depot.root.child(".handoff", false).unwrap().open(&bad).unwrap().remove(|| Ok(())).unwrap();
    assert_eq!(publish(&depot, input(&sample(ImageFormat::Gif))), spare);
    drop(depot);
    drop(cold(&dir, 3 + week));
    assert!(spare.path(&root).exists());
    let depot = cold(&dir, 3 + week * 2);
    assert_eq!(depot.read(&spare), Err(Missing));
    assert!(depot.read(&old).is_ok());
    drop((depot, db));
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn sweep_joins_full_digest() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let key = publish(&depot, picture());
    let mut different = key.clone();
    different.hex.replace_range(..4, if key.hex.starts_with("0000") { "1111" } else { "0000" });
    assert_eq!(different.leaf(), key.leaf());
    let db = Connection::open(&store.path).unwrap();
    let message = crate::session::user_message(
        MessageSource::Human,
        key.hex.clone(),
        vec![different.stub()],
    );
    db.execute(
        "INSERT INTO messages(session_id,seq,id,data) VALUES ('s',0,'m',?)",
        [serde_json::to_string(&message).unwrap()],
    )
    .unwrap();
    let path = key.path(&depot.root.path);
    let shard = fs::shard(&depot.root, &key.hex[..2], &key.hex[2..4], false).unwrap();
    let temp = format!(".tmp-{}", "0".repeat(32));
    shard.publish(&temp, b"partial", || Ok(())).unwrap();
    shard.publish(".tmp-not-ours", b"keep", || Ok(())).unwrap();
    drop((shard, depot, db));
    store.close().unwrap();
    drop(cold(&dir, 1));
    drop(cold(&dir, 604_800_001));
    assert!(!path.exists());
    assert!(!path.with_file_name(temp).exists());
    assert!(path.with_file_name(".tmp-not-ours").exists());
    disk::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn replaced_lease_cannot_split_a_live_store() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let key = publish(&depot, picture());
    let path = key.path(&depot.root.path);
    disk::rename(dir.join(fs::LEASE), dir.join("old-lock")).unwrap();
    assert_eq!(depot.read(&key), Err(Unavailable));
    let other = Store::new(dir.clone());
    assert!(other.attachments().is_err());
    assert!(path.is_file());
    assert!(!depot.root.path.join(".gc").exists());
    other.close().unwrap();
    drop(depot);
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}


fn two_orphans() -> (PathBuf, [PathBuf; 2]) {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let paths = [picture(), input(&sample(ImageFormat::Gif))].map(|img| {
        publish(&depot, img).path(&depot.root.path)
    });
    store.close().unwrap();
    (dir, paths)
}

#[test]
fn partial_round_has_no_authority() {
    let (dir, paths) = two_orphans();
    let week = 604_800_000;
    gc::FAIL_AFTER_MARK.set(true);
    drop(cold(&dir, 1));
    assert!(!dir.join("attachments/.gc/complete").exists());
    assert_eq!(dir.join("attachments/.gc").read_dir().unwrap().count(), 1);
    drop(cold(&dir, 1 + week));
    drop(cold(&dir, week * 2));
    assert!(paths.iter().all(|p| p.exists()));
    drop(cold(&dir, week * 2 + 1));
    assert_eq!(paths.iter().filter(|p| p.exists()).count(), 1);
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn late_second_object_never_partially_deletes() {
    let (dir, paths) = two_orphans();
    drop(cold(&dir, 1));
    let complete = dir.join("attachments/.gc/complete");
    let before = disk::read(&complete).unwrap();
    gc::EXPIRE_AT_HASH.set(2);
    drop(cold(&dir, 604_800_001));
    assert_eq!(gc::EXPIRE_AT_HASH.get(), 0);
    assert!(disk::read(complete).unwrap() == before);
    assert!(paths.iter().all(|p| p.exists()));
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn one_delete_rotates_fairly() {
    let (dir, paths) = two_orphans();
    drop(cold(&dir, 1));
    for i in 0..4 {
        let parent = paths[0].parent().unwrap();
        let scratch = parent.join(format!(".tmp-{i:032x}"));
        let root = fs::data_dir(&dir).unwrap();
        let shard = fs::shard(&fs::open_root(&root, false).unwrap(),
            parent.parent().unwrap().file_name().unwrap().to_str().unwrap(),
            parent.file_name().unwrap().to_str().unwrap(), false).unwrap();
        shard.publish(scratch.file_name().unwrap().to_str().unwrap(), b"tmp", || Ok(())).unwrap();
        drop((root, shard));
        let count = || parent.read_dir().unwrap().count() + paths.iter().skip(1).filter(|p| p.exists()).count();
        let before = count();
        drop(cold(&dir, 604_800_001 + i));
        assert_eq!(count() + 1, before);
    }
    assert!(paths.iter().all(|p| !p.exists()));
    disk::remove_dir_all(dir).unwrap();
}

use gc::Phase;
const WEEK: i64 = 604_800_000;

fn traced(dir: &Path, wall: i64, steps: &[(Phase, u64, i64)]) -> Vec<Phase> {
    let db = Connection::open(dir.join("ref.db")).unwrap();
    let (opened, trace) = gc::probe(wall, steps, || gc::open(dir, &db, true));
    assert!(matches!(opened, Ok(Opened::Shared { depot: Some(_), .. })));
    assert!(trace.contains(&Phase::BeforeLease) && trace.ends_with(&[Phase::Finish]));
    trace
}

fn orphan() -> (PathBuf, PathBuf, PathBuf) {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let key = publish(&depot, picture());
    let file = key.path(&depot.root.path);
    let mark = depot.root.path.join(".gc").join(key.hex);
    store.close().unwrap();
    (dir, file, mark)
}

#[test]
fn sweep_clock_begins_under_exclusion() {
    for late in [false, true] {
        let (dir, file, mark) = orphan();
        let now = if late { 1 } else { WEEK + 1 };
        if !late { drop(cold(&dir, 1)); }
        let delta = if late { WEEK } else { -WEEK + 10 };
        let trace = traced(&dir, now, &[(Phase::BeforeLease, WEEK as u64, delta)]);
        assert!(trace.contains(&Phase::Start) && trace.contains(&Phase::Seal));
        assert!(!trace.contains(&Phase::Unlink) && file.is_file());
        let saved: serde_json::Value = serde_json::from_slice(&disk::read(&mark).unwrap()).unwrap();
        let complete = disk::read(mark.with_file_name("complete")).unwrap();
        let seal: serde_json::Value = serde_json::from_slice(&complete[40..]).unwrap();
        let since = if late { WEEK + 1 } else { 1 };
        assert!(saved["since"] == since && seal["at"] == now + delta);
        drop(cold(&dir, since + WEEK - 1));
        assert!(file.exists());
        let trace = traced(&dir, since + WEEK, &[]);
        assert_eq!(trace.iter().filter(|&&p| p == Phase::Unlink).count(), 1);
        assert!(!file.exists());
        disk::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn rollback_at_final_guard_keeps_object() {
    for changes in [
        vec![(Phase::Start, 0, 100), (Phase::BeforeUnlink, 1, -50)],
        vec![(Phase::Start, 0, 100), (Phase::BeforeSeal, 1, -50)],
        vec![(Phase::BeforeUnlink, 0, 2000)],
        vec![(Phase::BeforeUnlink, 2000, 0)],
        vec![(Phase::BeforeLease, 0, -(WEEK + 1))],
    ] {
        let (dir, file, _) = orphan();
        drop(cold(&dir, 1));
        let trace = traced(&dir, WEEK + 1, &changes);
        assert!(file.exists() && !trace.contains(&Phase::Unlink));
        if changes.iter().any(|c| c.0 == Phase::BeforeSeal) { assert!(!trace.contains(&Phase::Seal)); }
        disk::remove_dir_all(dir).unwrap();
    }
}

fn null_sessions(dir: &Path, n: usize) {
    let db = Connection::open(dir.join("ref.db")).unwrap();
    db.execute("WITH RECURSIVE nums(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM nums WHERE n<?)
        INSERT INTO sessions(id,info) SELECT printf('s%d',n),'{}' FROM nums", [n as i64]).unwrap();
}

#[test]
fn empty_inventory_skips_history() {
    let (dir, store) = fixture();
    assert!(store.attachments().is_ok());
    store.close().unwrap();
    null_sessions(&dir, 100_001);
    let root = dir.join("attachments");
    for old in [false, true] {
        if old {
            let data = fs::data_dir(&dir).unwrap();
            let gc = fs::open_root(&data, false).unwrap().child(".gc", true).unwrap();
            gc.publish("complete", b"preserved", || Ok(())).unwrap();
            disk::write(root.join("unknown"), b"untouched").unwrap();
        }
        let trace = traced(&dir, 1, &[]);
        assert!(trace.contains(&Phase::DirEof));
        for p in [Phase::Transaction, Phase::History, Phase::Handoff, Phase::Seal] {
            assert!(!trace.contains(&p));
        }
        if old { assert!(disk::read(root.join(".gc/complete")).unwrap() == b"preserved"); }
        else { assert!(!root.join(".gc").exists()); }
    }
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn null_stashes_consume_budget() {
    for extra in [0, 1] {
        let (dir, file, mark) = orphan();
        null_sessions(&dir, 100_000 + extra);
        let trace = traced(&dir, 1, &[]);
        assert!(trace.contains(&Phase::History) && file.exists());
        assert_eq!(trace.contains(&Phase::Seal), extra == 0);
        assert_eq!(mark.exists(), extra == 0);
        disk::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn expired_scan_starts_no_more_io() {
    for cut in [Phase::RowsEof, Phase::DirEof, Phase::ReadBlock, Phase::AfterHash,
        Phase::BeforeVerify, Phase::BeforeUnlink] {
        let (dir, file, _) = orphan();
        drop(cold(&dir, 1));
        let trace = traced(&dir, WEEK + 1, &[(cut, 2000, 0)]);
        let at = trace.iter().position(|p| *p == cut).unwrap();
        assert!(file.exists());
        assert!(!trace[at + 1..].iter().any(|p| matches!(p, Phase::Transaction | Phase::History |
            Phase::Handoff | Phase::Read | Phase::Sync | Phase::Verify | Phase::Seal | Phase::Unlink)));
        let good = traced(&dir, WEEK + 2, &[]);
        assert!(good.contains(&Phase::Unlink) && !file.exists());
        disk::remove_dir_all(dir).unwrap();
    }
}

// Separate negative denominator. Never select expectations using supports_sweep().
#[test]
#[ignore = "requires an independently provisioned unsupported volume"]
fn unsupported_storage_keeps_all_evidence() {
    let (dir, file, mark) = orphan();
    for t in [1, WEEK + 1, 2 * WEEK + 1] {
        let trace = traced(&dir, t, &[]);
        assert!(!trace.contains(&Phase::History) && !trace.contains(&Phase::Seal));
        assert!(file.is_file() && !mark.exists() && !mark.with_file_name("complete").exists());
    }
    let depot = cold(&dir, WEEK * 3);
    let key = publish(&depot, picture());
    assert!(depot.read(&key).unwrap() == sample(ImageFormat::Png));
    drop(depot);
    disk::remove_dir_all(dir).unwrap();
}

// Run alone, with an isolated VM controller observing this test's temp root.
// The controller changes the actual namespace and signals only after verifying
// the requested view; the server never receives an override for mount identity.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "VM controller required: bind, different device, hide and restore"]
fn sweep_rejects_split_mounts() {
    for target in ["gc", "handoff", "shard", "lease", "hidden"] {
        let (dir, file, mark) = orphan();
        let depot = cold(&dir, 1);
        depot.root.child(".handoff", true).unwrap();
        drop(depot);
        let complete = mark.with_file_name("complete");
        let before = disk::read(&complete).unwrap();
        let old = disk::read(&mark).unwrap();
        let barrier = |phase: &str| {
            let ready = dir.join(format!("{target}-{phase}"));
            disk::write(&ready, []).unwrap();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
            while ready.exists() {
                assert!(std::time::Instant::now() < end, "VM barrier missed");
                std::thread::yield_now();
            }
        };
        barrier("split");
        let db = Connection::open(dir.join("ref.db")).unwrap();
        let opened = gc::open_at(&dir, &db, true, WEEK + 1).unwrap();
        if let Opened::Shared { depot: Some(depot), .. } = opened {
            assert!(depot.publish(picture()).is_err());
        }
        drop(db);
        barrier("restore");
        assert!(file.exists() && disk::read(&mark).unwrap() == old && disk::read(complete).unwrap() == before);
        for t in [WEEK + 1, WEEK * 2 + 1] {
            drop(cold(&dir, t));
            assert!(file.exists());
        }
        disk::remove_dir_all(dir).unwrap();
    }
}

#[cfg(all(test, windows))]
pub(crate) mod depot_probe {
    use crate::attachments::Failure;
    use std::{cell::Cell, sync::OnceLock};

    macro_rules! labels {
        ($vis:vis $name:ident { $($item:ident),+ $(,)? }) => {
            #[derive(Clone, Copy, PartialEq, Eq)]
            $vis enum $name { $($item),+ }
            impl $name {
                fn label(self) -> String {
                    match self { $(Self::$item => stringify!($item)),+ }.to_ascii_lowercase()
                }
            }
        };
    }

    labels!(pub(crate) Phase { Db, Data1, Xlock, Settings, Init, Xattach, Data2, Slock, Sattach, Binding, Checkout });
    labels!(pub(crate) Part { Sql, Root, Chain, System, Next, Leaf1, Leaf2, Directory, Private,
        Sealed, Mkdir, Child, Lock, Create, Reopen, Stage, Marker, Lease, Depot, Guard, Scan });
    labels!(pub(crate) Site { Send, Recv, Mkdir, Open, Timeout, Wal, Sync, Foreign, Migrate, Query, Shape, Bound,
        Full, Previous, Restore, Readbusy, Zero, Reset, Begin, Update, Rows, Commit, Exclusive,
        Pointer, Database, Binding, Dataid, Markerid, Content, Guardid, First, Extra, Unexpected,
        Component, Length, Oldid, Newid, Chainid, Createdid, Flush, Contend, Verify, Write, Metadata,
        Readonly, Flush1, Flush2, Rename, Resync, Read, Reread, Enumerate, Record, Utf, Descriptor,
        Encoding, Prefix, Drive, Volume, Ntfs, Guidapi, Guidform, Dosapi, Dosmatch, Info, Attrs,
        Guidsize, Guidutf, Dossize, Dosutf, Parentsize, Parentutf, Childsize, Childutf,
        Notdir, Casequery, Caseflags, Zeroindex, Zeroserial, Crossvol, Reserved, Empty, Long,
        Trailing, Separator, Ntopen, Mismatch, Parentapi, Childapi, Streamerr, Streampresent,
        Streamname, Notfile, Links, Token, Tokeninfo, Userconvert, Userfree, Usertext, Psecurity,
        Pdacl, Pace, Pacetype, Pacesize, Ownersid, Ownerconvert, Ownerfree, Ownertext, Ownertrust,
        Allowsid, Allowconvert, Allowfree, Allowtext, Allowtrust, Inherittrust, Descriptorfree,
        Otherallow, Privatechain, Ssecurity, Service, Sowner, Sdacl, Sace, Sacetype, Sacesize,
        Ssid, Smutate, Msid, Mconvert, Mfree, Mtext, Mowner, Mdacl, Mace, Macetype, Mio, Muser,
        Mwriter, Mfinal, Mrelease });
    labels!(pub(crate) Code { None, Busy, Missing, Damaged, Unavailable, Before, Unknown });
    labels!(Depth { D1, D2, D3, D4, D5, D6, D7, D8, More });
    labels!(Place { Temp, Leaf, Unknown });
    labels!(Diff { Same, Case, Short, Unicode, Other, Shape });

    #[derive(Clone, Copy)]
    pub(crate) struct Hit {
        phase: Phase, part: Part, site: Site, code: Code,
        prior: Option<(Phase, Part, Site, Code)>,
        pos: Option<(Depth, Place)>,
        diff: Option<(Diff, Diff)>,
    }

    thread_local! {
        static ARM: Cell<bool> = const { Cell::new(false) };
        static PARENT: Cell<bool> = const { Cell::new(false) };
        static CHANNEL: Cell<Option<Site>> = const { Cell::new(None) };
        static CURRENT: Cell<Option<Hit>> = const { Cell::new(None) };
    }
    static FINAL: OnceLock<Hit> = OnceLock::new();

    pub(crate) fn arm() { ARM.set(true); }
    pub(crate) fn take_arm() -> bool {
        let active = ARM.replace(false);
        PARENT.set(active);
        active
    }
    pub(crate) fn channel(site: Site) { if PARENT.get() { CHANNEL.set(Some(site)); } }
    pub(crate) fn begin(active: bool) {
        if active {
            restore(Some(Hit { phase: Phase::Db, part: Part::Sql, site: Site::Mkdir,
                code: Code::None, prior: None, pos: None, diff: None }));
        }
    }
    pub(crate) fn snapshot() -> Option<Hit> { CURRENT.get() }
    pub(crate) fn restore(saved: Option<Hit>) { CURRENT.set(saved); }
    fn change(f: impl FnOnce(&mut Hit)) {
        if let Some(mut hit) = snapshot() { f(&mut hit); restore(Some(hit)); }
    }
    pub(crate) fn enter(phase: Phase) {
        change(|h| {
            h.phase = phase; h.code = Code::None; h.prior = None;
            h.pos = None; h.diff = None;
        });
    }
    pub(crate) fn point(part: Part, site: Site) {
        change(|h| {
            h.part = part; h.site = site; h.prior = None;
            h.pos = None; h.diff = None;
        });
    }

    pub(in crate::attachments) fn position(depth: usize, total: usize) {
        change(|h| {
            if h.phase != Phase::Data1 || h.part != Part::Next { return; }
            let child = depth + 1;
            let bucket = match child {
                1 => Depth::D1, 2 => Depth::D2, 3 => Depth::D3, 4 => Depth::D4,
                5 => Depth::D5, 6 => Depth::D6, 7 => Depth::D7, 8 => Depth::D8,
                _ => Depth::More,
            };
            let place = if child == total { Place::Leaf } else { Place::Temp };
            h.pos = Some((bucket, place));
        });
    }

    fn guid_parent(path: &str) -> bool {
        let Some((prefix, rest)) = path.split_once('{') else { return false };
        let Some((guid, suffix)) = rest.split_once('}') else { return false };
        if !prefix.eq_ignore_ascii_case(r"\\?\Volume") || guid.len() != 36 || guid.contains(['\\', '/']) {
            return false;
        }
        suffix.is_empty() || suffix.strip_prefix('\\').is_some_and(|parts|
            parts.split('\\').all(|part| !part.is_empty() && !part.contains('/')))
    }

    fn looks_short(name: &str) -> bool {
        if !name.is_ascii() { return false; }
        let stem = match name.split_once('.') {
            Some((stem, ext)) if (1..=3).contains(&ext.len()) && !ext.contains('.') => stem,
            Some(_) => return false,
            None => name,
        };
        stem.len() <= 8 && stem.rsplit_once('~').is_some_and(|(prefix, digits)|
            !prefix.is_empty() && !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
    }

    fn difference(want: &str, got: &str, leaf: bool) -> Diff {
        if want == got { return Diff::Same; }
        if want.eq_ignore_ascii_case(got) { return Diff::Case; }
        if leaf && looks_short(want) { return Diff::Short; }
        if !want.is_ascii() || !got.is_ascii() { return Diff::Unicode; }
        Diff::Other
    }

    pub(in crate::attachments) fn mismatch(root: &str, text: &str, actual: &str) {
        change(|h| {
            if (h.phase, h.part, h.site) != (Phase::Data1, Part::Next, Site::Mismatch) || h.pos.is_none() {
                return;
            }
            let Some((parent, tail)) = actual.rsplit_once('\\') else {
                h.diff = Some((Diff::Shape, Diff::Shape));
                return;
            };
            let want = root.trim_end_matches('\\');
            let parent_diff = if guid_parent(want) && guid_parent(parent) {
                difference(want, parent, false)
            } else { Diff::Shape };
            let tail_diff = if tail.is_empty() || tail.contains('/') {
                Diff::Shape
            } else { difference(text, tail, true) };
            h.diff = Some((parent_diff, tail_diff));
        });
    }

    pub(crate) fn fallback(part: Part, site: Site) {
        change(|h| {
            h.prior = Some((h.phase, h.part, h.site, Code::None));
            h.part = part;
            h.site = site;
        });
    }
    pub(crate) fn name_error(api: bool, utf: bool) {
        if api { return; }
        change(|h| h.site = match h.site {
            Site::Guidapi => if utf { Site::Guidutf } else { Site::Guidsize },
            Site::Dosapi => if utf { Site::Dosutf } else { Site::Dossize },
            Site::Parentapi => if utf { Site::Parentutf } else { Site::Parentsize },
            Site::Childapi => if utf { Site::Childutf } else { Site::Childsize },
            other => other,
        });
    }
    pub(crate) fn checking_owner() -> bool {
        snapshot().is_some_and(|h| h.site == Site::Ownertrust)
    }
    pub(crate) fn trust(inherit_only: bool) {
        change(|h| h.site = if h.site == Site::Ownertext { Site::Ownertrust }
            else if inherit_only { Site::Inherittrust } else { Site::Allowtrust });
    }
    pub(crate) fn at(site: Site) { change(|h| h.site = site); }
    pub(crate) fn code(code: Code) { change(|h| h.code = code); }
    pub(crate) fn failure(f: &Failure) {
        change(|h| if h.code == Code::None {
            h.code = match f {
                Failure::Busy => Code::Busy, Failure::Damaged => Code::Damaged,
                Failure::Missing => Code::Missing, Failure::Unavailable => Code::Unavailable,
                _ => Code::None,
            };
        });
    }
    pub(crate) fn prior(saved: Option<Hit>) {
        if let Some(old) = saved {
            change(|h| if h.part == Part::Lock && h.site == Site::Ntopen
                && h.code == Code::Missing && old.phase == Phase::Xlock {
                h.prior = Some((old.phase, old.part, old.site, old.code));
            });
        }
    }
    pub(crate) fn finish(code: Code) {
        if let Some(mut h) = CURRENT.take() {
            if h.code == Code::None { h.code = code; }
            let _ = FINAL.set(h);
        }
    }
    pub(crate) fn report(same_input: bool) {
        if let Some(site) = CHANNEL.get() {
            println!("depot=checkout/channel/{}/none", site.label());
        } else if let Some(h) = FINAL.get() {
            if let Hit { phase: Phase::Data1, part: Part::Next, site: Site::Mismatch,
                code: Code::Unavailable, prior: None, pos: Some((depth, place)),
                diff: Some((parent, tail)) } = *h
            {
                let (place, source) = if same_input { (place, "same") } else { (Place::Unknown, "changed") };
                println!("depot=data1/next/mismatch/unavailable/path/{}/{}/{source}/{}/{}",
                    depth.label(), place.label(), parent.label(), tail.label());
                return;
            }
            let prior = h.prior.map_or_else(String::new, |(d, p, s, c)|
                format!("/prior/{}/{}/{}/{}", d.label(), p.label(), s.label(), c.label()));
            println!("depot={}/{}/{}/{}{prior}", h.phase.label(), h.part.label(), h.site.label(), h.code.label());
        } else {
            println!("depot=unknown");
        }
    }
}
