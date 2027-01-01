use super::*;
use image::{DynamicImage, ImageFormat};
use rusqlite::Connection;
use std::fs as disk;
use std::io::Cursor;

fn sample(format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(2, 2)
        .write_to(&mut bytes, format)
        .unwrap();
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
    let app1 =
        b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
    bytes.splice(2..2, *app1);
    [1, 2].map(|value| {
        bytes[30] = value;
        let stub = depot.publish(input(&bytes)).unwrap();
        let key = Key::parse(&stub).unwrap().unwrap();
        assert!(depot.read(&key).unwrap() == bytes);
        stub
    })
}

#[cfg(windows)]
#[path = "../../tests/common/windows_temp.rs"]
mod windows_temp;

#[cfg(windows)]
pub(crate) use windows_temp::fixture_temp;

#[cfg(not(windows))]
pub(crate) fn fixture_temp() -> PathBuf {
    std::env::temp_dir()
}

fn fixture() -> (PathBuf, Store) {
    let dir = fixture_temp().join(format!("ref 图片 (#%)-{}", crate::util::random_hex(16)));
    let store = Store::new(dir.clone());
    (dir, store)
}

fn publish(depot: &Depot, img: ImageData) -> Key {
    Key::parse(&depot.publish(img).unwrap()).unwrap().unwrap()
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
    assert_eq!(key.path(root), root.join("ab").join("cd").join(leaf));
    assert_eq!(key.stub().id, Some(format!("blob:v1:abcd{tail}")));
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    assert_eq!(depot.read(&key), Err(Missing));
    assert!(!depot.root.join("ab").exists());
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
        let path = key.path(&depot.root);
        assert!(path.is_file());
        assert_eq!(publish(&depot, input(&bytes)), key);
        assert_eq!(depot.read(&key).unwrap(), bytes);
    }
    let mut animation = Vec::new();
    {
        let mut gif = gif::Encoder::new(&mut animation, 2, 2, &[0, 0, 0, 255, 255, 255]).unwrap();
        for color in [0, 1] {
            gif.write_frame(&gif::Frame::from_indexed_pixels(2, 2, vec![color; 4], None))
                .unwrap();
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
    for data in [
        "",
        "!!!=",
        "Zg",
        "Zg= ",
        "data:image/png;base64,Zg==",
        "Zm9v",
    ] {
        assert_eq!(
            depot.publish(ImageData::new("image/png", data)),
            Err(Invalid)
        );
    }
    let mut wrong = picture();
    wrong.mime = "image/jpeg".into();
    assert_eq!(depot.publish(wrong), Err(Invalid));
    let mut huge = Vec::new();
    {
        let mut gif = gif::Encoder::new(&mut huge, 8192, 8192, &[0; 6]).unwrap();
        gif.write_frame(&gif::Frame::from_indexed_pixels(1, 1, vec![0], None))
            .unwrap();
    }
    assert_eq!(depot.publish(input(&huge)), Err(Limit));
    assert_eq!(
        ingest(store.clone(), vec![picture(); MAX_IMAGES + 1]).await,
        Err(Limit.message())
    );
    let mut large = ImageData::new("image/png", "A".repeat(MAX_BYTES.div_ceil(3) * 4));
    assert_eq!(encoded_size(&large), Err(Limit));
    large.data.pop();
    large.data.push('=');
    assert_eq!(
        ingest(store.clone(), vec![large.clone(), large, picture()]).await,
        Err(Limit.message())
    );
    let name = Some("local name".to_owned());
    let images = vec![NamedImage {
        image: key.stub(),
        name: name.clone(),
    }];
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
    assert_eq!(
        reqwest::Url::parse(&url).unwrap().to_file_path().unwrap(),
        dunce::canonicalize(key.path(&depot.root)).unwrap()
    );
    for action in ["deny", "ask"] {
        let cfg = Config {
            permission: ref_config::PermissionRules::from_value(
                &serde_json::json!({"read": action}),
            )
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
fn private_atomic_publish_does_not_clobber() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let other = Store::new(dir.clone());
    let second = other.attachments().unwrap();
    let key = std::thread::scope(|scope| {
        let a = scope.spawn(|| publish(&depot, picture()));
        let b = publish(&second, picture());
        assert_eq!(a.join().unwrap(), b);
        b
    });
    let path = key.path(&depot.root);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        for p in path.ancestors().skip(1).take(3) {
            assert_eq!(p.metadata().unwrap().mode() & 0o777, 0o700);
        }
    }
    let err = publish_new(&path, b"replacement").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::AlreadyExists);
    assert_eq!(path.parent().unwrap().read_dir().unwrap().count(), 1);
    assert_eq!(depot.read(&key).unwrap(), sample(ImageFormat::Png));
    drop((depot, second));
    other.close().unwrap();
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn matching_marker_rebinds_after_close() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let id = depot.identity.clone();
    drop(depot);
    store.close().unwrap();

    let db = Connection::open_with_flags(
        dir.join("ref.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .unwrap();
    let root = dir.join("attachments");
    let marker = root.join(".store-id");
    assert_eq!(disk::read(&marker).unwrap(), id.as_bytes());

    let changed = db
        .execute(
            "UPDATE attachment_store SET bound=0 WHERE singleton=1 AND id=? AND bound=1",
            [&id],
        )
        .unwrap();
    assert_eq!(changed, 1);

    let rebound = open(&dir, &db).unwrap();
    assert_eq!(rebound.identity, id);
    let bound: i64 = db
        .query_row(
            "SELECT bound FROM attachment_store WHERE singleton=1 AND id=?",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(bound, 1);
    drop((rebound, db));
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn missing_or_changed_object() {
    let (dir, store) = fixture();
    let depot = store.attachments().unwrap();
    let source = dir.join("client.jpg");
    let mut bytes = sample(ImageFormat::Jpeg);
    // A small little-endian EXIF IFD with one orientation tag.
    let app1 =
        b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
    bytes.splice(2..2, *app1);
    disk::write(&source, &bytes).unwrap();
    let original = input(&disk::read(&source).unwrap());
    let key = publish(&depot, original.clone());
    let db = Connection::open(&store.path).unwrap();
    for sid in ["one", "two"] {
        let m =
            crate::session::user_message(MessageSource::Human, "image".into(), vec![key.stub()]);
        db.execute(
            "INSERT INTO messages(session_id,seq,id,data) VALUES (?1,0,?2,?3)",
            rusqlite::params![sid, m.id, serde_json::to_string(&m).unwrap()],
        )
        .unwrap();
    }
    disk::write(&source, b"edited after sending").unwrap();
    disk::remove_file(source).unwrap();
    let path = key.path(&depot.root);
    assert_eq!(depot.read(&key).unwrap(), bytes);
    disk::remove_file(&path).unwrap();
    assert_eq!(depot.read(&key), Err(Missing));
    assert!(depot.model_uri(&key, &Config::default(), "build").is_none());
    let mut changed = bytes.clone();
    changed[30] = 2; // only APP1 metadata, same length and dimensions
    assert_ne!(publish(&depot, input(&changed)), key);
    assert_eq!(depot.read(&key), Err(Missing));
    assert_eq!(publish(&depot, original.clone()), key);
    disk::write(&path, &changed).unwrap();
    assert_eq!(depot.read(&key), Err(Damaged));
    for sid in ["one", "two"] {
        let messages = store.load_messages_range(sid, 0, 1).unwrap();
        let (_, img) = human_images(&messages[0]).next().unwrap();
        assert_eq!(Key::parse(img).unwrap().unwrap(), key);
    }
    db.execute("DELETE FROM messages", []).unwrap();
    drop(db);
    assert_eq!(depot.publish(original), Err(Damaged));
    drop(depot);
    store.close().unwrap();
    let store = Store::new(dir.clone());
    let reopened = store.attachments().unwrap();
    assert_eq!(reopened.read(&key), Err(Damaged));
    assert_eq!(disk::read(&path).unwrap(), changed);
    disk::write(&path, &bytes).unwrap();
    assert_eq!(reopened.read(&key).unwrap(), bytes);
    drop(reopened);
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn bound_reopen_preserves_unknown_files() {
    let (dir, store) = fixture();
    let bytes = sample(ImageFormat::Png);
    let key = publish(&store.attachments().unwrap(), input(&bytes));
    store.close().unwrap();

    let root = dir.join("attachments");
    let image = key.path(&root);
    let mark = root.join(".gc").join(&key.hex);
    let temp = image.with_file_name(format!(".tmp-{}", "0".repeat(32)));
    disk::create_dir(mark.parent().unwrap()).unwrap();
    disk::write(&mark, b"{").unwrap();
    disk::write(&temp, b"partial").unwrap();

    let store = Store::new(dir.clone());
    let depot = store.attachments().unwrap();
    assert_eq!(depot.read(&key).unwrap(), bytes);
    assert_eq!(publish(&depot, input(&bytes)), key);
    drop(depot);
    store.close().unwrap();

    assert_eq!(disk::read(image).unwrap(), bytes);
    assert_eq!(disk::read(mark).unwrap(), b"{");
    assert_eq!(disk::read(temp).unwrap(), b"partial");
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn unbound_ignores_ds_store_and_tmp_entries() {
    let dir = fixture_temp().join(format!("ref-unbound-extra-{}", crate::util::random_hex(16)));
    let root = dir.join("attachments");
    disk::create_dir_all(&root).unwrap();
    disk::write(root.join(".DS_Store"), b"finder").unwrap();
    disk::write(root.join(".tmp-leftover"), b"partial").unwrap();

    let store = Store::new(dir.clone());
    let depot = store.attachments().unwrap();
    let key = publish(&depot, picture());
    assert_eq!(depot.read(&key).unwrap(), sample(ImageFormat::Png));
    assert_eq!(disk::read(root.join(".DS_Store")).unwrap(), b"finder");
    assert_eq!(disk::read(root.join(".tmp-leftover")).unwrap(), b"partial");
    drop(depot);
    store.close().unwrap();
    disk::remove_dir_all(dir).unwrap();
}

#[test]
fn mismatched_marker_refuses_takeover_and_keeps_text_working() {
    let (dir, store) = fixture();
    let id = store.attachments().unwrap().identity.clone();
    store.close().unwrap();

    let root = dir.join("attachments");
    let marker = root.join(".store-id");
    let foreign = if id.starts_with('0') {
        "1".repeat(32)
    } else {
        "0".repeat(32)
    };
    disk::write(&marker, foreign.as_bytes()).unwrap();

    let db = Connection::open(&store.path).unwrap();
    let changed = db
        .execute(
            "UPDATE attachment_store SET bound=0 WHERE singleton=1 AND id=? AND bound=1",
            [&id],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let text = crate::session::user_message(MessageSource::Human, "text".into(), vec![]);
    db.execute(
        "INSERT INTO messages(session_id,seq,id,data) VALUES ('s',0,?1,?2)",
        rusqlite::params![text.id, serde_json::to_string(&text).unwrap()],
    )
    .unwrap();

    let store = Store::new(dir.clone());
    assert!(store.attachments().is_err());
    assert_eq!(store.load_messages_range("s", 0, 1).unwrap()[0].id, text.id);
    store.close().unwrap();

    let bound: i64 = db
        .query_row(
            "SELECT bound FROM attachment_store WHERE singleton=1 AND id=?",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(bound, 0);
    drop(db);
    assert_eq!(disk::read(&marker).unwrap(), foreign.as_bytes());
    disk::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn existing_775_and_symlink_root_are_usable() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    let base = fixture_temp().join(format!("ref-perm-sym-{}", crate::util::random_hex(16)));
    let data = base.join("data");
    let real_root = base.join("real-attachments");
    disk::create_dir_all(&data).unwrap();
    disk::create_dir_all(&real_root).unwrap();
    disk::set_permissions(&data, disk::Permissions::from_mode(0o775)).unwrap();
    disk::set_permissions(&real_root, disk::Permissions::from_mode(0o775)).unwrap();
    symlink(&real_root, data.join("attachments")).unwrap();

    let store = Store::new(data.clone());
    let depot = store.attachments().unwrap();
    let key = publish(&depot, picture());
    assert_eq!(depot.read(&key).unwrap(), sample(ImageFormat::Png));
    let blob = key.path(&depot.root);
    assert_eq!(blob.metadata().unwrap().mode() & 0o777, 0o600);
    assert_eq!(
        blob.parent().unwrap().metadata().unwrap().mode() & 0o777,
        0o700
    );
    // Existing 0775 directories were not chmodded or rejected.
    assert_eq!(real_root.metadata().unwrap().mode() & 0o777, 0o775);
    drop(depot);
    store.close().unwrap();
    disk::remove_dir_all(base).unwrap();
}
