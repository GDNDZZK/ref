use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{AnimationDecoder, DynamicImage, ImageFormat};
use serde_json::{Value, json};
use std::fs;
use std::io::Cursor;

fn digest(src: &str) -> String {
    format!("{:x}", Sha256::digest(src.as_bytes()))
}

#[test]
fn binding_and_paths() {
    let fixtures = include_str!("../../../proto/fixtures/markdown-images.json");
    let cases: Vec<Value> = serde_json::from_str(fixtures).unwrap();
    for case in cases {
        let text = case["markdown"].as_str().unwrap();
        let actual: Vec<_> = sources(text).map(CowStr::into_string).collect();
        assert_eq!(json!(actual), case["sources"], "{}", case["name"]);
        for src in actual {
            assert_eq!(bound_source(text, &digest(&src)), Ok(src));
        }
    }
    let text = "![alt ![](inner)](outer)\n\n$![](math)$\n\n```\n![](code)\n```";
    assert_eq!(sources(text).collect::<Vec<_>>(), [CowStr::from("outer")]);
    assert_eq!(bound_source(text, &digest("inner")), Err(Unbound));
    let url = format!("https://EXAMPLE.org/a?sig={}", "A".repeat(8192));
    let text = format!("{}\n\n![x][r]\n\n[r]: {url}", "![](a) ".repeat(12));
    assert_eq!(bound_source(&text, &digest(&url)), Ok(url));
    assert_eq!(local::path("a+b%2520%20c").unwrap(), Path::new("a+b%20 c"));
    for bad in [
        "http://foo.org/x",
        "data:image/png,a",
        "file://host/dir/img",
        "file:///img?x",
        "file:///img#x",
        "//host/share",
        "\\\\?\\C:\\file",
        "a%00b",
        "a%FF",
        "a%1",
        "a%2fb",
        "a%5Cb",
    ] {
        assert!(matches!(classify(bad), Err(Permission)), "{bad}");
    }
    #[cfg(windows)]
    {
        for bad in ["C:img", "C:/NUL.png", "C:/a:b", "CON", "aux.txt"] {
            assert!(matches!(classify(bad), Err(Permission)), "{bad}");
        }
        assert_eq!(local::path("file:///C:/img").unwrap(), Path::new("C:/img"));
    }
    #[cfg(unix)]
    assert!(matches!(classify("C:/img"), Err(Permission)));
}

fn read(cwd: &Path, src: &str, rules: Value) -> Result<Vec<u8>> {
    let cfg = Config {
        permission: ref_config::PermissionRules::from_value(&rules).0,
        ..Default::default()
    };
    local::read_local(cwd, &local::path(src)?, &cfg, "build", None)
}

#[test]
fn local_permissions_cover_input_and_target() {
    let base = std::env::temp_dir().join(format!("preview-{}", crate::util::random_hex(8)));
    let cwd = base.join("cwd");
    fs::create_dir_all(&cwd).unwrap();
    let target = base.join("图 片");
    fs::write(&target, b"image").unwrap();
    fs::write(cwd.join("a"), b"local").unwrap();
    let absolute = target.to_str().unwrap().replace('\\', "/");
    let uri = format!("file:///{}", absolute.trim_start_matches('/'));
    for src in [&absolute[..], &uri, "../图%20片"] {
        assert_eq!(read(&cwd, src, json!({})).unwrap(), b"image");
        for action in ["ask", "deny"] {
            let rules = json!({"read":{"*图 片":action}});
            assert_eq!(read(&cwd, src, rules), Err(Permission));
        }
    }
    let normalized = dunce::canonicalize(&target).unwrap();
    let raw = normalized.to_str().unwrap().replace('\\', "/");
    let encoded = raw.replace(' ', "%20");
    let uri = format!("file:///{}", encoded.trim_start_matches('/'));
    for src in [&raw, &encoded, &uri] {
        let allow_one = json!({"read":{"*":"deny", (raw.clone()):"allow"}});
        assert_eq!(read(&cwd, src, allow_one).unwrap(), b"image");
    }
    let allowed = json!({"read":"allow"});
    assert_eq!(read(&cwd, "./a", allowed).unwrap(), b"local");
    let canonical = dunce::canonicalize(cwd.join("a")).unwrap();
    let full = canonical.to_str().unwrap();
    let explicit = json!({"read":{"*":"deny", (full):"allow"}});
    assert_eq!(read(&cwd, full, explicit).unwrap(), b"local");
    assert_eq!(
        local::read_local(&cwd, &target, &Config::default(), "build", Some(&cwd)),
        Err(Permission)
    );
    let denied = json!({"read":{(full):"deny"}});
    assert_eq!(read(&cwd, "./%61", denied), Err(Permission));
    assert_eq!(
        read(&cwd, "missing", json!({"read":"ask"})),
        Err(Permission)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = cwd.join("alias");
        symlink(&target, &link).unwrap();
        assert_eq!(read(&cwd, "alias", json!({})).unwrap(), b"image");
        let entrance = link.to_str().unwrap();
        for action in ["ask", "deny"] {
            let rule = json!({"read":{(entrance):action}});
            assert_eq!(read(&cwd, "./alias", rule), Err(Permission));
            let rule = json!({"read":{"alias":action}});
            assert_eq!(read(&cwd, "alias", rule), Err(Permission));
        }
        assert_eq!(
            local::read_local(&cwd, &link, &Config::default(), "build", Some(&cwd)),
            Err(Permission)
        );
        fs::remove_file(&link).unwrap();
        symlink("a", &link).unwrap();
        let rules = json!({"read":{(full):"ask"}});
        assert_eq!(read(&cwd, "alias", rules), Err(Permission));
        let socket = std::os::unix::net::UnixListener::bind(cwd.join("socket")).unwrap();
        assert_eq!(read(&cwd, "socket", json!({})), Err(Permission));
        drop(socket);
    }
    fs::remove_dir_all(base).unwrap();
}

#[test]
fn local_permissions_cover_the_resolved_entry_before_following_links() {
    #[cfg(unix)]
    use std::os::unix::fs::{symlink as symlink_dir, symlink as symlink_file};
    #[cfg(windows)]
    use std::os::windows::fs::{symlink_dir, symlink_file};

    let base = std::env::temp_dir().join(format!("preview-{}", crate::util::random_hex(8)));
    fs::create_dir_all(base.join("real/sub")).unwrap();
    let base = dunce::canonicalize(base).unwrap();
    let real = base.join("real");
    let target = real.join("allowed");
    let entry = real.join("restricted");
    fs::write(&target, b"image").unwrap();
    fs::write(base.join("restricted"), b"decoy").unwrap();
    symlink_file(&target, &entry).unwrap();
    symlink_dir(&real, base.join("alias")).unwrap();
    symlink_dir(real.join("sub"), base.join("via")).unwrap();

    for src in [
        "real/sub/../restricted",
        "alias/restricted",
        "via/../restricted",
    ] {
        assert_eq!(read(&base, src, json!({})).unwrap(), b"image");
        for action in ["ask", "deny"] {
            let rule = json!({"read":{(entry.to_str().unwrap()):action}});
            assert_eq!(read(&base, src, rule.clone()), Err(Permission), "{src}");
            assert_eq!(read(&base, "real/allowed", rule).unwrap(), b"image");
        }
    }
    fs::remove_dir_all(base).unwrap();
}

pub(super) fn sample(format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(2, 2)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

fn animated_webp() -> Vec<u8> {
    let still = sample(ImageFormat::WebP);
    let mut bytes = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x12\0\0\0\x01\0\0\x01\0\0".to_vec();
    bytes.extend_from_slice(b"ANIM\x06\0\0\0\0\0\0\0\0\0");
    for _ in 0..2 {
        bytes.extend_from_slice(b"ANMF");
        let size = (still.len() - 12 + 16) as u32;
        bytes.extend_from_slice(&size.to_le_bytes());
        bytes.extend_from_slice(b"\0\0\0\0\0\0\x01\0\0\x01\0\0\x64\0\0\x02");
        bytes.extend_from_slice(&still[12..]);
    }
    let len = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    bytes
}

fn disposal_apng(metadata: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_compression(png::Compression::NoCompression);
    encoder.set_animated(2, 3).unwrap();
    if metadata {
        encoder
            .add_text_chunk("Note".into(), "beacon".into())
            .unwrap();
    }
    let mut writer = encoder.write_header().unwrap();
    writer.set_dispose_op(png::DisposeOp::Background).unwrap();
    writer.set_frame_delay(1, 3).unwrap();
    let mut first = [255, 0, 0, 255].repeat(4);
    first[12..].copy_from_slice(&[37, 42, 17, 0]);
    writer.write_image_data(&first).unwrap();
    writer.set_frame_delay(9, 0).unwrap();
    writer.set_frame_dimension(1, 1).unwrap();
    writer.write_image_data(&[0, 0, 255, 255]).unwrap();
    writer.finish().unwrap();
    bytes
}

fn disposal_webp(metadata: bool, last_ms: u32) -> Vec<u8> {
    use image::{Rgba, RgbaImage};

    let mut bytes = b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x12\0\0\0\x01\0\0\x01\0\0".to_vec();
    bytes.extend_from_slice(b"ANIM\x06\0\0\0\0\0\0\0\x03\0");
    let mut red = RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 255]));
    red.put_pixel(1, 1, Rgba([37, 42, 17, 0]));
    let blue = RgbaImage::from_pixel(1, 1, Rgba([0, 0, 255, 255]));
    for (pixels, delay, flags) in [(red, 125, 3), (blue, last_ms, 2)] {
        let edge = (pixels.width() - 1) as u8;
        let mut still = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(pixels)
            .write_to(&mut still, ImageFormat::WebP)
            .unwrap();
        let payload = &still.get_ref()[12..];
        bytes.extend_from_slice(b"ANMF");
        bytes.extend_from_slice(&((16 + payload.len()) as u32).to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0, edge, 0, 0, edge, 0, 0]);
        bytes.extend_from_slice(&delay.to_le_bytes()[..3]);
        bytes.push(flags);
        bytes.extend_from_slice(payload);
    }
    if metadata {
        bytes[20] |= 0x0c;
        bytes.extend_from_slice(b"EXIF\x06\0\0\0beaconXMP \x06\0\0\0beacon");
    }
    let len = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    bytes
}

fn check_animation_copy(input: &[u8], times: [(u32, u32); 2]) {
    use image::codecs::png::PngDecoder;
    use image::metadata::LoopCount;

    let image = observer_attachment(input).unwrap();
    assert_eq!(image.mime, "image/png");
    assert!(image.id.is_none() && image.size.is_none());
    let bytes = STANDARD.decode(image.data).unwrap();
    assert!(!bytes.windows(6).any(|w| w == b"beacon"));
    let mut chunks = &bytes[8..];
    let mut controls = 0;
    while !chunks.is_empty() {
        let len = u32::from_be_bytes(chunks[..4].try_into().unwrap()) as usize;
        let body = &chunks[8..8 + len];
        match &chunks[4..8] {
            b"fcTL" => {
                controls += 1;
                assert!(body[4..12] == [0, 0, 0, 2, 0, 0, 0, 2]);
                assert!(body[12..20] == [0; 8] && body[24..] == [0, 0]);
            }
            b"IDAT" | b"fdAT" => assert!(!input.windows(len).any(|w| w == body)),
            b"IHDR" | b"acTL" | b"IEND" => {}
            _ => panic!("unexpected output chunk"),
        }
        chunks = &chunks[len + 12..];
    }
    assert_eq!(controls, 2);
    let decoder = PngDecoder::new(Cursor::new(bytes)).unwrap().apng().unwrap();
    assert!(matches!(decoder.loop_count(), LoopCount::Finite(n) if n.get() == 3));
    let mut frames = decoder.into_frames();
    for (index, (num, den)) in times.into_iter().enumerate() {
        let frame = frames.next().unwrap().unwrap();
        assert_eq!(frame.delay(), image::Delay::from_numer_denom_ms(num, den));
        let mut expected = [0; 16];
        if index == 0 {
            expected[..12].copy_from_slice(&[255, 0, 0, 255].repeat(3));
        } else {
            expected[..4].copy_from_slice(&[0, 0, 255, 255]);
        }
        assert!(frame.buffer().as_raw().as_slice() == expected);
    }
    assert!(frames.next().is_none());
}

#[test]
fn observer_animation_rebuilds_pixels() {
    for metadata in [false, true] {
        check_animation_copy(&disposal_apng(metadata), [(1000, 3), (90, 1)]);
        check_animation_copy(&disposal_webp(metadata, 70_000), [(125, 1), (70_000, 1)]);
    }
    for (count, error) in [(0_u32, InvalidImage), (1, InvalidImage), (9000, Limit)] {
        let mut apng = disposal_apng(false);
        let ctl = apng.windows(4).position(|w| w == b"acTL").unwrap();
        apng[ctl + 4..ctl + 8].copy_from_slice(&count.to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(&apng[ctl..ctl + 12]);
        apng[ctl + 12..ctl + 16].copy_from_slice(&crc.sum().to_be_bytes());
        assert_eq!(observer_attachment(&apng).err(), Some(error));
    }
    let mut apng = disposal_apng(false);
    let last = apng.windows(4).rposition(|w| w == b"fdAT").unwrap();
    apng[last + 8] ^= 1;
    assert!(matches!(observer_attachment(&apng), Err(InvalidImage)));
    let mut webp = disposal_webp(false, 100);
    let last = webp.windows(4).rposition(|w| w == b"VP8L").unwrap();
    webp[last + 8] ^= 1;
    assert!(matches!(observer_attachment(&webp), Err(InvalidImage)));
    let too_long = disposal_webp(false, 65_537);
    assert!(matches!(observer_attachment(&too_long), Err(Limit)));
    assert!(matches!(
        observer_attachment(&vec![0; MAX_BYTES + 1]),
        Err(Limit)
    ));
}

#[test]
fn decode_limits() {
    use decode::decode_preview;
    use image::codecs::gif::{GifDecoder, GifEncoder};
    use image::codecs::webp::WebPDecoder;
    for format in [
        ImageFormat::Png,
        ImageFormat::Jpeg,
        ImageFormat::Gif,
        ImageFormat::WebP,
    ] {
        let input = sample(format);
        let image = decode_preview(&input, false).unwrap();
        let bytes = STANDARD.decode(image.data).unwrap();
        assert_eq!(ref_tools::image_mime(&bytes), Some(image.mime.as_str()));
        let decoded = image::load_from_memory(&bytes).unwrap();
        if format != ImageFormat::Jpeg {
            assert_eq!(decoded.to_rgba8().get_pixel(0, 0)[3], 0);
        }
        assert!(decode_preview(&input[..input.len() / 2], false).is_err());
    }
    for invalid in ["<html>", "<svg/>", "PK\x03\x04", "GIF89a"] {
        assert_eq!(decode_preview(invalid.as_bytes(), false), Err(InvalidImage));
    }
    let mut gif = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut gif);
        for _ in 0..2 {
            encoder
                .encode_frame(image::Frame::new(image::RgbaImage::new(2, 2)))
                .unwrap();
        }
    }
    let image = decode_preview(&gif, false).unwrap();
    let decoded = GifDecoder::new(Cursor::new(STANDARD.decode(image.data).unwrap())).unwrap();
    assert_eq!(decoded.into_frames().collect_frames().unwrap().len(), 2);
    gif[6..10].fill(0xff);
    assert_eq!(decode_preview(&gif, false), Err(Limit));
    let webp = animated_webp();
    let image = decode_preview(&webp, false).unwrap();
    let decoded = WebPDecoder::new(Cursor::new(STANDARD.decode(image.data).unwrap())).unwrap();
    assert_eq!(decoded.into_frames().collect_frames().unwrap().len(), 2);
    assert_eq!(decode_preview(&webp, true).unwrap().mime, "image/png");
    assert_eq!(decode_preview(&vec![0; MAX_BYTES + 1], false), Err(Limit));
}

#[test]
fn truncated_jpeg_with_embedded_eoi_is_not_a_preview() {
    let mut image = sample(ImageFormat::Jpeg);
    let thumbnail = sample(ImageFormat::Jpeg);
    let len = (thumbnail.len() + 2) as u16;
    let mut app = vec![0xff, 0xe2];
    app.extend_from_slice(&len.to_be_bytes());
    app.extend(thumbnail);
    image.splice(2..2, app);
    image.truncate(image.len() - 2);
    assert_eq!(decode::decode_preview(&image, false), Err(InvalidImage));
}

#[test]
fn reject_mismatched_webp_before_decoding() {
    let mut oversized = animated_webp();
    let index = oversized.windows(4).rposition(|v| v == b"VP8L").unwrap();
    oversized[index + 9..index + 13].copy_from_slice(&0x0fff_ffffu32.to_le_bytes());
    for gui in [false, true] {
        assert_eq!(decode::decode_preview(&oversized, gui), Err(Limit));
    }
    let mut bad_length = animated_webp();
    bad_length[index + 4..index + 8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        decode::decode_preview(&bad_length, false),
        Err(InvalidImage)
    );
    for tail in [b"EXIF\xff\xff\xff\xff".as_slice(), b"XMP \x01\0\0\0ab"] {
        let mut metadata = animated_webp();
        metadata.extend_from_slice(tail);
        let len = (metadata.len() - 8) as u32;
        metadata[4..8].copy_from_slice(&len.to_le_bytes());
        assert_eq!(decode::decode_preview(&metadata, false), Err(InvalidImage));
    }
    let mut nested = animated_webp();
    nested.extend_from_slice(&[0; 2]);
    let len = (nested.len() - 8) as u32;
    nested[4..8].copy_from_slice(&len.to_le_bytes());
    let frame_len = (nested.len() - index + 16) as u32;
    nested[index - 20..index - 16].copy_from_slice(&frame_len.to_le_bytes());
    assert_eq!(decode::decode_preview(&nested, false), Err(InvalidImage));
    let mut static_vp8 = animated_webp()[..30].to_vec();
    static_vp8[20] = 0;
    static_vp8.extend_from_slice(b"VP8 \x0a\0\0\0\0\0\0\x9d\x01\x2a\xff\x3f\xff\x3f");
    let len = (static_vp8.len() - 8) as u32;
    static_vp8[4..8].copy_from_slice(&len.to_le_bytes());
    assert_eq!(decode::decode_preview(&static_vp8, true), Err(Limit));
}

#[test]
fn tall_png_and_animation_work_limits() {
    let mut png = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(1, 32768)
        .write_to(&mut png, ImageFormat::Png)
        .unwrap();
    assert!(decode::decode_preview(png.get_ref(), false).is_ok());
    let mut bytes = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut bytes, 4096, 4096, &[0; 6]).unwrap();
        let frame = gif::Frame::from_indexed_pixels(1, 1, vec![0], None);
        for _ in 0..9 {
            encoder.write_frame(&frame).unwrap();
        }
    }
    assert_eq!(decode::decode_preview(&bytes, false), Err(Limit));
}

#[tokio::test]
async fn mock_isolation_and_revalidation_in_flight() {
    let base = std::env::temp_dir().join(format!("preview-{}", crate::util::random_hex(8)));
    let cwd = base.join("sandbox");
    fs::create_dir_all(&cwd).unwrap();
    let cwd = dunce::canonicalize(cwd).unwrap();
    fs::write(base.join("outside"), sample(ImageFormat::Png)).unwrap();
    fs::write(cwd.join("inside"), sample(ImageFormat::Png)).unwrap();
    let mut opts = crate::HubOptions::new(base.join("data"));
    opts.sandbox_cwd = Some(cwd.clone());
    opts.is_mock = true;
    let hub = Hub::new(opts);
    let conn = hub.add_conn();
    {
        let mut state = conn.lock();
        state.hello = true;
        state.frontend = true;
        state.watch_all = true;
    }
    let raw = include_str!("../../../proto/fixtures/session_event/info.json");
    let fixture: Value = serde_json::from_str(raw).unwrap();
    let mut info: ref_proto::SessionInfo = serde_json::from_value(fixture["info"].clone()).unwrap();
    info.cwd = cwd.to_str().unwrap().into();
    let text = "![](inside) ![](../outside) ![](../absent) ![](https://img.example/test)";
    let mut msg =
        crate::session::user_message(ref_proto::MessageSource::Human, text.into(), vec![]);
    msg.role = Role::Assistant;
    msg.time_end = Some(1);
    let cfg = Arc::new(Config::default());
    let s = Session::new(info, vec![msg.clone()], cfg.clone(), false, false);
    hub.insert_session(s.clone());
    let request = async |src: &str| get(&hub, &conn, &s.id, &msg.id, 0, &digest(src)).await;
    assert_eq!(request("inside").await.unwrap().mime, "image/png");
    assert_eq!(request("../outside").await, Err(Permission));
    assert_eq!(request("../absent").await, Err(Permission));
    assert_eq!(request("https://img.example/test").await, Err(Permission));
    let preview = Preview {
        binding: Binding {
            hub: hub.clone(),
            conn: conn.clone(),
            session: s.clone(),
            mid: msg.id.clone(),
            part: 0,
            cfg: cfg.clone(),
            cwd: s.info().cwd,
            agent: s.info().agent,
        },
        text: text.into(),
        resolved: None,
    };
    crate::ops::persist(&hub, &s);
    {
        let mut st = s.lock();
        st.window_start_seq = 1;
        st.messages.clear();
    }
    assert_eq!(preview.recheck(), Ok(()));
    // A page can be restored and then undone while its request is decoding.
    {
        let mut st = s.lock();
        st.window_start_seq = 0;
        st.messages.push(msg.clone());
    }
    assert_eq!(preview.recheck(), Ok(()));
    s.lock().messages.clear();
    assert_eq!(preview.recheck(), Err(Unbound));
    s.lock().messages.push(msg);
    s.lock().cfg = Arc::new(Config::default());
    assert_eq!(preview.recheck(), Err(Unbound));
    s.lock().cfg = cfg;
    conn.lock().watch_all = false;
    assert_eq!(preview.recheck(), Err(Unbound));
    conn.lock().watch.insert(s.id.clone());
    assert_eq!(preview.recheck(), Ok(()));
    conn.kill.cancel();
    assert_eq!(preview.recheck(), Err(Unbound));
}

#[cfg(windows)]
#[test]
fn windows_normalizes_read_rules_without_changing_tools() {
    let rules = json!({"read":{"*":"deny", "C:/dir/*":"allow", "C:/dir/secret":"ask"}});
    let mut cfg = Config {
        permission: ref_config::PermissionRules::from_value(&rules).0,
        ..Default::default()
    };
    assert_eq!(cfg.preview_read_for("build", r"C:\dir\file"), Action::Allow);
    assert_eq!(cfg.preview_read_for("build", r"C:\dir\secret"), Action::Ask);
    assert_eq!(
        cfg.permission_for("build", "read", r"C:\dir\file"),
        Action::Deny
    );
    let rules = json!({"read":{r"C:\dir\*":"ask", r"C:\dir\secret":"allow"}});
    let agent = cfg.agents.entry("build".into()).or_default();
    agent.permission = ref_config::PermissionRules::from_value(&rules).0;
    assert_eq!(cfg.preview_read_for("build", "C:/dir/file"), Action::Ask);
    assert_eq!(
        cfg.preview_read_for("build", "C:/dir/secret"),
        Action::Allow
    );
}
