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
    assert_eq!(read(&cwd, "missing", json!({"read":"ask"})), Err(Permission));
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = cwd.join("alias");
        symlink(&target, &link).unwrap();
        assert_eq!(read(&cwd, "alias", json!({})).unwrap(), b"image");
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

pub(super) fn sample(format: ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgba8(2, 2).write_to(&mut bytes, format).unwrap();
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

#[test]
fn decode_limits() {
    use decode::decode_preview;
    use image::codecs::gif::{GifDecoder, GifEncoder};
    use image::codecs::webp::WebPDecoder;
    for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Gif, ImageFormat::WebP] {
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
            encoder.encode_frame(image::Frame::new(image::RgbaImage::new(2, 2))).unwrap();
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
