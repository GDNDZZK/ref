mod common;

use base64::{Engine, engine::general_purpose::STANDARD};
use common::*;
use futures_util::{SinkExt, StreamExt};
use ref_proto::{
    ClientFrame, ERR_READ_ONLY, ImageData, MessageSource, NotifyKind, Request, ServerFrame,
    SessionEvent, ToastLevel,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMsg;

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

const FULL_TOKEN: &str = "full-secret";
const OBSERVER_TOKEN: &str = "observer-secret";
const PNG_BASE64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

// The depot's worker slots are process-wide. Keep independent cases out of each other's slots.
static ATTACHMENT_FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn start_server(idle_timeout: i64) -> (ref_server::Running, String, std::path::PathBuf) {
    let m = mock(Arc::new(|_, _| Reply::Text("pong".into()))).await;
    let cfg = config(&m.url);
    let dir = temp_dir("observer");
    let mut opts = hub_options(cfg, &dir);
    opts.idle_timeout = idle_timeout;
    let (auth, _) = ref_server::ws::resolve_hosts(&["127.0.0.1".into()], FULL_TOKEN.into());
    let auth = auth.with_observer_token(Some(OBSERVER_TOKEN.into()));
    let running = ref_server::start(opts, "127.0.0.1", 0, auth)
        .await
        .unwrap_or_else(|_| panic!("observer start"));
    let url = format!("ws://127.0.0.1:{}/", running.addr.port());
    let work = dir.join("work");
    assert!(std::fs::create_dir_all(&work).is_ok());
    std::mem::forget(m);
    (running, url, work)
}

async fn send(ws: &mut Ws, id: u64, req: Request) {
    let text = serde_json::to_string(&ClientFrame { id: Some(id), req })
        .unwrap_or_else(|_| panic!("frame encoding failed"));
    assert!(ws.send(WsMsg::text(text)).await.is_ok(), "send failed");
}

async fn response_coded(
    ws: &mut Ws,
    id: u64,
    other: &mut Vec<ServerFrame>,
) -> (bool, Value, Option<String>, Option<String>) {
    let fut = async {
        while let Some(m) = ws.next().await {
            let WsMsg::Text(t) = m.unwrap_or_else(|_| panic!("receive failed")) else {
                continue;
            };
            let f: ServerFrame =
                serde_json::from_str(&t).unwrap_or_else(|_| panic!("invalid frame"));
            match f {
                ServerFrame::Response {
                    id: rid,
                    ok,
                    result,
                    error,
                    code,
                } if rid == id => return (ok, result, error, code),
                frame => other.push(frame),
            }
        }
        panic!("socket closed before response");
    };
    tokio::time::timeout(TIMEOUT, fut)
        .await
        .expect("response timeout")
}

fn hello_req(cwd: &std::path::Path, token: Option<&str>, notify: Vec<NotifyKind>) -> Request {
    Request::Hello {
        client: "test".into(),
        version: ref_proto::PROTOCOL_VERSION,
        cwd: cwd.to_string_lossy().into(),
        token: token.map(str::to_string),
        notify,
        client_pid: None,
        relaunch_args: None,
        client_cwd: None,
    }
}

#[tokio::test]
async fn observer_attach_reports_barrier_after_reply() {
    let (running, url, dir) = start_server(-1).await;
    let hub = &running.hub;
    let s = session(hub, &dir, MAIN_SESSION, BUILD).await;
    for text in ["damaged", "suffix"] {
        s.lock().messages.push(ref_server::session::user_message(
            MessageSource::Human,
            text.into(),
            vec![],
        ));
    }
    ref_server::ops::close_session(hub, &s).await;
    let db = rusqlite::Connection::open(&hub.store.path).unwrap_or_else(|_| panic!("open"));
    assert!(matches!(
        db.execute(
            "UPDATE messages SET data='{' WHERE session_id=? AND seq=0",
            [&s.id]
        ),
        Ok(1)
    ));
    drop(db);
    let live = ref_server::ops::get_or_load(hub, &s.id)
        .await
        .unwrap_or_else(|_| panic!("load"));
    let other = hello_conn(hub);
    other.lock().watch_all = true;
    for token in [OBSERVER_TOKEN, FULL_TOKEN] {
        let (mut ws, _) = tokio_tungstenite::connect_async(&url)
            .await
            .unwrap_or_else(|_| panic!("connect"));
        send(&mut ws, 1, hello_req(&dir, Some(token), vec![])).await;
        assert!(response_coded(&mut ws, 1, &mut vec![]).await.0);
        send(&mut ws, 2, attach_request(&live, None)).await;
        let mut before = vec![];
        let (ok, value, _, _) = response_coded(&mut ws, 2, &mut before).await;
        send(&mut ws, 3, Request::Ping).await;
        let mut after = vec![];
        assert!(response_coded(&mut ws, 3, &mut after).await.0);
        assert!(
            ok && value["snapshot"]["start_seq"] == 1 && value["snapshot"]["total_messages"] == 2
        );
        let warnings = |frames: &[ServerFrame]| {
            frames
                .iter()
                .filter(|f| match f {
                    ServerFrame::Event {
                        session_id,
                        event: SessionEvent::Error { text },
                    } => {
                        assert!(token == OBSERVER_TOKEN && session_id == &s.id && !text.is_empty());
                        true
                    }
                    ServerFrame::Toast {
                        level: ToastLevel::Warn,
                        text,
                    } => {
                        assert!(token == FULL_TOKEN && !text.is_empty());
                        true
                    }
                    ServerFrame::Response { .. } => panic!("duplicate reply"),
                    _ => false,
                })
                .count()
        };
        assert_eq!(
            (
                warnings(&before),
                warnings(&after),
                warnings(&other.out.drain())
            ),
            (0, 1, 0)
        );
    }
    hub.shutdown.cancel();
    assert!(running.task.await.is_ok());
}

#[tokio::test]
async fn observer_cannot_trigger_preview() {
    let (running, url, dir) = start_server(-1).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    send(&mut ws, 1, hello_req(&dir, Some(OBSERVER_TOKEN), vec![])).await;
    assert!(response_coded(&mut ws, 1, &mut vec![]).await.0);
    let req = Request::GetImage {
        session_id: "not-live".into(),
        image_id: format!("message:m0:{}", "a".repeat(64)),
    };
    send(&mut ws, 2, req).await;
    let (ok, _, _, code) = response_coded(&mut ws, 2, &mut vec![]).await;
    assert!(!ok);
    assert_eq!(code.as_deref(), Some(ERR_READ_ONLY));
    running.hub.shutdown.cancel();
    running.task.await.unwrap();
}

fn private_jpeg() -> ImageData {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::new(2, 3))
        .unwrap();
    // APP1 with a little-endian EXIF ImageDescription, not part of the pixels.
    let app1 = b"\xff\xe1\0\x2aExif\0\0II*\0\x08\0\0\0\x01\0\x0e\x01\x02\0\
                 \x08\0\0\0\x1a\0\0\0\0\0\0\0private\0";
    bytes.splice(2..2, app1.iter().copied());
    ImageData::new("image/jpeg", STANDARD.encode(bytes))
}

#[tokio::test]
async fn observer_never_receives_attachment_diagnostics() {
    const ECHO: &str = "observer-private-echo";
    const PUBLIC: &str = "HTTP 429: model request failed";
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let m = mock(Arc::new(|_, body| {
        let message = body["messages"].as_array().unwrap().last().unwrap();
        let echo = format!("{ECHO} {}", message["content"]);
        Reply::Status(429, json!({"error": {"message": echo}}).to_string())
    }))
    .await;
    let mut cfg = config(&m.url);
    cfg.providers
        .get_mut("mock")
        .unwrap()
        .models
        .get_mut("m")
        .unwrap()
        .images = true;
    let (hub, work) = hub_with(cfg, "observer-errors", |o| o.retry_limit = Some(2));
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;
    let owner = hello_conn(&hub);
    owner.lock().notify.insert(NotifyKind::TurnError);
    let watch = hello_conn(&hub);
    watch.lock().readonly = true;
    call(&hub, &watch, Request::WatchAll { enabled: true }).await;
    let req = Request::Prompt {
        session_id: s.id.clone(),
        text: "inspect [Image 1]".into(),
        images: vec![ImageData::new("image/png", PNG_BASE64)],
    };
    call(&hub, &owner, req).await;
    wait_idle(&s).await;
    assert_eq!(m.count(), 2);
    assert!(
        m.bodies()
            .iter()
            .all(|body| body.to_string().contains("data:image/"))
    );
    let frames = watch.out.drain();
    assert!(
        !frames
            .iter()
            .any(|f| matches!(f, ServerFrame::Notify { .. }))
    );
    let delivered = owner.out.drain();
    let errors = delivered.iter().filter_map(|frame| match frame {
        ServerFrame::Notify {
            notify_kind: NotifyKind::TurnError,
            detail,
            ..
        } => Some(detail.as_deref()),
        _ => None,
    });
    assert!(errors.eq([Some(PUBLIC)]));
    let visible = serde_json::to_string(&frames).unwrap_or_else(|_| panic!("observer events"));
    for needle in [ECHO, "data:image/", PNG_BASE64, "file:///", "blob:v1:"] {
        assert!(!visible.contains(needle), "observer echo");
    }
    assert!(frames.iter().any(|frame| matches!(
        frame, ServerFrame::Event { event: SessionEvent::Error { text }, .. } if text == PUBLIC
    )));
    assert!(frames.iter().any(|frame| matches!(
        frame, ServerFrame::Event { event: SessionEvent::Info { info }, .. }
        if matches!(&info.status, ref_proto::SessionStatus::Retrying { error, .. } if error == PUBLIC)
    )));
    let reconnected = hello_conn(&hub);
    reconnected.lock().readonly = true;
    let attached = call(&hub, &reconnected, attach_request(&s, None)).await;
    assert!(attached["snapshot"]["info"]["last_error"] == PUBLIC);
    let req = Request::Messages {
        session_id: s.id.clone(),
        before: None,
        start_seq: Some(0),
        end_seq: None,
        limit: None,
    };
    let page = call(&hub, &reconnected, req).await;
    assert!(page["messages"].as_array().unwrap().last().unwrap()["error"] == PUBLIC);
    ref_server::ops::close_session(&hub, &s).await;
    let saved = hub.store.load(&s.id).unwrap_or_else(|_| panic!("history"));
    assert!(saved.info.last_error.as_deref() == Some(PUBLIC));
    assert!(saved.messages.last().unwrap().error.as_deref() == Some(PUBLIC));
}

// Non-RGBA input makes it possible to distinguish rebuilding from ancillary chunk removal.
fn animation(webp: bool, metadata: bool) -> Vec<u8> {
    let pixels = [
        [10, 255, 0, 0, 20, 255, 30, 255],
        [80, 255, 90, 255, 0, 0, 100, 255],
    ];
    let mut bytes = Vec::new();
    if !webp {
        let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
        encoder.set_color(png::ColorType::GrayscaleAlpha);
        encoder.set_animated(2, 3).unwrap();
        encoder.set_dispose_op(png::DisposeOp::Background).unwrap();
        if metadata {
            encoder
                .add_text_chunk("Comment".into(), "private!".into())
                .unwrap();
        }
        let mut writer = encoder.write_header().unwrap();
        for (i, frame) in pixels.iter().enumerate() {
            writer.set_frame_delay(1 + i as u16, 10).unwrap();
            writer.write_image_data(frame).unwrap();
        }
        writer.finish().unwrap();
        return bytes;
    }
    bytes.extend_from_slice(b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x12\0\0\0\x01\0\0\x01\0\0");
    bytes.extend_from_slice(b"ANIM\x06\0\0\0\0\0\0\0\x03\0");
    for (i, frame) in pixels.iter().enumerate() {
        let rgba = image::RgbaImage::from_fn(2, 2, |x, y| {
            let j = 2 * (x + 2 * y) as usize;
            image::Rgba([frame[j], frame[j], frame[j], frame[j + 1]])
        });
        let mut still = std::io::Cursor::new(Vec::new());
        rgba.write_to(&mut still, image::ImageFormat::WebP).unwrap();
        let chunk = &still.get_ref()[12..];
        bytes.extend_from_slice(b"ANMF");
        bytes.extend_from_slice(&(16 + chunk.len() as u32).to_le_bytes());
        bytes.extend_from_slice(b"\0\0\0\0\0\0\x01\0\0\x01\0\0");
        bytes.extend_from_slice(&[100 + 100 * i as u8, 0, 0, 3]);
        bytes.extend_from_slice(chunk);
    }
    if metadata {
        bytes[20] |= 0x0c;
        bytes.extend_from_slice(b"EXIF\x08\0\0\0private!XMP \x08\0\0\0private!");
    }
    let len = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&len.to_le_bytes());
    bytes
}

fn animation_frames(bytes: &[u8], webp: bool) -> Vec<image::Frame> {
    use image::AnimationDecoder;
    let input = std::io::Cursor::new(bytes);
    let frames = if webp {
        image::codecs::webp::WebPDecoder::new(input)
            .unwrap()
            .into_frames()
    } else {
        image::codecs::png::PngDecoder::new(input)
            .unwrap()
            .apng()
            .unwrap()
            .into_frames()
    };
    frames
        .collect_frames()
        .unwrap_or_else(|_| panic!("frame decode"))
}

#[tokio::test]
async fn observer_animations_are_reencoded() {
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let (running, url, work) = start_server(-1).await;
    let s = session(&running.hub, &work, MAIN_SESSION, BUILD).await;
    let connect = || async {
        let (ws, _) = tokio_tungstenite::connect_async(url.as_str())
            .await
            .unwrap_or_else(|_| panic!("connect"));
        ws
    };
    let mut owner = connect().await;
    let mut observer = connect().await;
    for (ws, token) in [(&mut owner, FULL_TOKEN), (&mut observer, OBSERVER_TOKEN)] {
        send(ws, 1, hello_req(&work, Some(token), vec![])).await;
        assert!(response_coded(ws, 1, &mut vec![]).await.0);
    }
    for (webp, metadata) in [(false, false), (true, false), (false, true), (true, true)] {
        let source = animation(webp, metadata);
        let mime = if webp { "image/webp" } else { "image/png" };
        let original = ImageData::new(mime, STANDARD.encode(&source));
        let req = Request::Prompt {
            session_id: s.id.clone(),
            text: "look [Image 1]".into(),
            images: vec![original.clone()],
        };
        send(&mut owner, 2, req).await;
        let (ok, sent, _, _) = response_coded(&mut owner, 2, &mut vec![]).await;
        assert!(ok);
        wait_idle(&s).await;
        let get = Request::GetImage {
            session_id: s.id.clone(),
            image_id: ref_proto::image_id(sent["message_id"].as_str().unwrap(), 1, 0),
        };
        send(&mut owner, 3, get.clone()).await;
        let (ok, full, _, _) = response_coded(&mut owner, 3, &mut vec![]).await;
        assert!(ok && full == json!({"image": original, "resource": "original-v1"}));
        send(&mut observer, 3, get).await;
        let (ok, result, _, _) = response_coded(&mut observer, 3, &mut vec![]).await;
        assert!(ok);
        let image = &result["image"];
        assert!(
            result
                == json!({
                    "image": {"mime": "image/png", "data": image["data"]},
                    "resource": "observer-v1",
                })
        );
        let bytes = STANDARD
            .decode(image["data"].as_str().unwrap())
            .unwrap_or_else(|_| panic!("invalid display data"));
        assert!(bytes != source);
        assert!(bytes.len() <= 20 << 20 && bytes[25] == png::ColorType::Rgba as u8);
        assert!(!bytes.windows(8).any(|w| w == b"private!"));
        assert!(bytes.windows(12).any(|w| w == b"acTL\0\0\0\x02\0\0\0\x03"));
        let input = animation_frames(&source, webp);
        let display = animation_frames(&bytes, false);
        assert!(input.len() == 2 && display.len() == 2);
        for (a, b) in input.iter().zip(&display) {
            assert!(a.buffer() == b.buffer() && a.delay() == b.delay());
        }
    }
    running.hub.shutdown.cancel();
    assert!(running.task.await.is_ok());
}

#[tokio::test]
async fn observer_bound_attachment() {
    let (running, url, work) = start_server(-1).await;
    let _fixture = ATTACHMENT_FIXTURE.lock().await;
    let hub = &running.hub;
    let s = session(hub, &work, MAIN_SESSION, BUILD).await;
    let owner = hello_conn(hub);
    let (mut obs, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    send(&mut obs, 1, hello_req(&work, Some(OBSERVER_TOKEN), vec![])).await;
    assert!(response_coded(&mut obs, 1, &mut vec![]).await.0);

    let original = private_jpeg();
    let prompt = |image| Request::Prompt {
        session_id: s.id.clone(),
        text: "look [Image 1]".into(),
        images: vec![image],
    };
    let mut supplied = original.clone();
    supplied.id = Some("untrusted".into());
    supplied.size = Some(1);
    let sent = call(hub, &owner, prompt(supplied)).await;
    wait_idle(&s).await;
    let mid = sent["message_id"].as_str().unwrap();
    let id = ref_proto::image_id(mid, 1, 0);
    let internal = s.lock().messages[0].image(&id).unwrap().clone();
    assert!(internal.is_stub());
    let len = STANDARD.decode(&original.data).unwrap().len() as u64;
    assert_eq!(internal.size, Some(len));
    let key = internal.id.clone().unwrap();
    assert!(key.starts_with("blob:v1:"));
    let forged = prompt(internal.clone());
    assert!(ref_server::api::handle(hub, &owner, forged).await.is_err());

    send(&mut obs, 2, attach_request(&s, None)).await;
    let (ok, snapshot, _, _) = response_coded(&mut obs, 2, &mut vec![]).await;
    assert!(ok && !snapshot.to_string().contains(&key));
    let stub = &snapshot["snapshot"]["messages"][0]["parts"][1];
    assert!(stub["type"] == "image");
    assert!(stub["id"] == id && stub["data"] == "");
    assert!(stub.get("resource").is_none());
    let get = |image_id: String| Request::GetImage {
        session_id: s.id.clone(),
        image_id,
    };
    let full = call(hub, &owner, get(id.clone())).await;
    assert!(full == json!({"image": original, "resource": "original-v1"}));
    send(&mut obs, 3, get(id.clone())).await;
    let (ok, result, _, _) = response_coded(&mut obs, 3, &mut vec![]).await;
    assert!(ok);
    let image: ImageData =
        serde_json::from_value(result["image"].clone()).unwrap_or_else(|_| panic!("invalid image"));
    assert!(result == json!({"image": image, "resource": "observer-v1"}));
    assert!(image.mime == "image/jpeg");
    assert!(image.id.is_none() && image.size.is_none() && image.data != original.data);
    let display = STANDARD.decode(image.data).unwrap();
    assert!(!display.windows(4).any(|w| w == b"Exif"));
    assert!(!display.windows(7).any(|w| w == b"private"));
    assert!(matches!(
        image::guess_format(&display),
        Ok(image::ImageFormat::Jpeg)
    ));
    let decoded = image::load_from_memory(&display).unwrap_or_else(|_| panic!("display decode"));
    assert_eq!((decoded.width(), decoded.height()), (2, 3));

    let alias = format!("{mid}:01:0");
    for forged in [key.clone(), ref_proto::image_id(mid, 0, 0), alias] {
        send(&mut obs, 4, get(forged)).await;
        let (ok, result, error, code) = response_coded(&mut obs, 4, &mut vec![]).await;
        assert!(!ok && result.is_null() && !error.unwrap().contains(&key));
        assert!(!matches!(
            code.as_deref(),
            Some("attachment_missing" | "attachment_damaged")
        ));
    }
    // Assistants also carry MessageSource::Human. Source alone cannot authorize
    // a reference, and an older prompt on disk must not override this live role.
    s.lock().messages[0].role = ref_proto::Role::Assistant;
    send(&mut obs, 4, get(id.clone())).await;
    let (ok, result, _, code) = response_coded(&mut obs, 4, &mut vec![]).await;
    assert!(!ok && result.is_null() && code.is_none());
    s.lock().messages[0].role = ref_proto::Role::User;
    for req in [
        prompt(original.clone()),
        undo_request(&s, None),
        Request::RemoveQueued {
            session_id: s.id.clone(),
            message_id: mid.into(),
        },
        get(format!("{mid}:m0:{}", "a".repeat(64))),
    ] {
        send(&mut obs, 5, req).await;
        let (ok, _, _, code) = response_coded(&mut obs, 5, &mut vec![]).await;
        assert!(!ok && code.as_deref() == Some(ERR_READ_ONLY));
    }

    // Simulate a dangling reference and an inconsistent length in this isolated live
    // transcript. The persisted row is still good: it must not mask either failure.
    let replace = |value| {
        let mut st = s.lock();
        let ref_proto::Part::Image { image, .. } = &mut st.messages[0].parts[1] else {
            panic!("expected a user image");
        };
        *image = value;
    };
    let mut missing = internal.clone();
    let mut absent = key.clone();
    let last = absent.pop().unwrap();
    absent.push(if last == '0' { '1' } else { '0' });
    missing.id = Some(absent);
    let mut changed = internal.clone();
    changed.size = Some(len + 1);
    let cases = [
        (missing, "attachment_missing"),
        (changed, "attachment_damaged"),
    ];
    for (value, expected) in cases {
        replace(value.clone());
        send(&mut obs, 6, get(id.clone())).await;
        let (ok, result, error, code) = response_coded(&mut obs, 6, &mut vec![]).await;
        assert!(!ok && result.is_null() && code.as_deref() == Some(expected));
        let error = error.unwrap();
        assert!(!error.contains("blob:") && !error.contains("attachments/"));
        let undo = undo_request(&s, Some(mid.into()));
        let failed = ref_server::api::handle(hub, &owner, undo).await;
        assert!(matches!(failed, Err(e) if e.code == Some(expected)));
        assert!(s.lock().messages[0].image(&id) == Some(&value));
    }
    // Inline bytes take precedence even if the legacy fields match a real reference.
    let mut inline = internal.clone();
    inline.data = original.data.clone();
    replace(inline);
    send(&mut obs, 6, get(id.clone())).await;
    let (ok, result, _, _) = response_coded(&mut obs, 6, &mut vec![]).await;
    assert!(ok && result == json!({"image": original}));

    replace(internal);
    let undone = call(hub, &owner, undo_request(&s, None)).await;
    assert!(undone["images"][0] == json!(original));
    send(&mut obs, 7, get(id)).await;
    let (ok, _, _, code) = response_coded(&mut obs, 7, &mut vec![]).await;
    assert!(!ok && code.is_none());
    running.hub.shutdown.cancel();
    running.task.await.unwrap();
}

// Hold the only blocking worker until GetImage has captured the binding. Then finish
// the read but delay polling its result until a competing undo or close has committed.
#[test]
fn observer_attachment_rechecks_after_io() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
        .block_on(attachment_races());
}

async fn attachment_races() {
    use ref_server::api::handle;
    let _fixture = ATTACHMENT_FIXTURE.lock().await;

    let (_mock, hub, work, s) = run_turn(
        Arc::new(|_, _| Reply::Text("ok".into())),
        "observer-attachment-races",
    )
    .await;
    let owner = hello_conn(&hub);
    let observer = hello_conn(&hub);
    observer.lock().readonly = true;
    // The only await in an old inline history read is the disk lookup. Change
    // the same physical row after the worker finishes but before polling again.
    let mut inline = ref_server::session::user_message(
        MessageSource::Human,
        "inline".into(),
        vec![ImageData::new("image/png", PNG_BASE64)],
    );
    let get = Request::GetImage {
        session_id: s.id.clone(),
        image_id: ref_proto::image_id(&inline.id, 1, 0),
    };
    let mut p = s.persisted();
    p.messages.push(inline.clone());
    hub.store.save(p);
    assert!(hub.store.flush().is_ok());
    s.lock().window_start_seq = 1;
    let mut read = std::pin::pin!(handle(&hub, &observer, get.clone()));
    assert!(futures_util::poll!(&mut read).is_pending());
    tokio::task::spawn_blocking(|| ()).await.unwrap();
    let ref_proto::Part::Image { image, .. } = &mut inline.parts[1] else {
        panic!("inline fixture");
    };
    image.size = Some(1);
    let mut p = s.persisted();
    p.window_start_seq = 0;
    p.messages.push(inline);
    hub.store.save(p);
    assert!(hub.store.flush().is_ok());
    assert!(matches!(read.await, Err(e) if e.code.is_none()));
    // Start a fresh live session after raw store.save above bumped the DB revision out-of-band.
    let s = session(&hub, &work, "live-races", BUILD).await;
    for close in [false, true] {
        let req = Request::Prompt {
            session_id: s.id.clone(),
            text: "[Image 1]".into(),
            images: vec![private_jpeg()],
        };
        let sent = call(&hub, &owner, req).await;
        wait_idle(&s).await;
        let mid = sent["message_id"].as_str().unwrap();
        let get = Request::GetImage {
            session_id: s.id.clone(),
            image_id: ref_proto::image_id(mid, 1, 0),
        };
        let mut changed = std::pin::pin!(handle(&hub, &observer, get.clone()));
        assert!(futures_util::poll!(&mut changed).is_pending());
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        s.lock().messages[0].role = ref_proto::Role::Assistant;
        assert!(matches!(changed.await, Err(e) if e.code.is_none()));
        s.lock().messages[0].role = ref_proto::Role::User;

        // Stale failures are private too. Prove this binding really is damaged
        // before changing either the binding or the reader's authority mid-read.
        let swap_size = |size: u64| {
            let mut st = s.lock();
            let ref_proto::Part::Image { image, .. } = &mut st.messages[0].parts[1] else {
                panic!("attachment fixture");
            };
            image.size.replace(size).unwrap()
        };
        let size = swap_size(1);
        let failed = handle(&hub, &observer, get.clone()).await;
        assert!(matches!(failed, Err(e) if e.code == Some("attachment_damaged")));
        let reader = hello_conn(&hub);
        let mut late = std::pin::pin!(handle(&hub, &reader, get.clone()));
        assert!(futures_util::poll!(&mut late).is_pending());
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        if close {
            reader.lock().readonly = true;
        } else {
            swap_size(size);
        }
        assert!(matches!(late.await, Err(e) if e.code.is_none()));
        if close {
            swap_size(size);
        }

        let (release, held) = std::sync::mpsc::channel();
        let worker = tokio::task::spawn_blocking(move || held.recv_timeout(TIMEOUT).unwrap());
        let mut read = std::pin::pin!(handle(&hub, &observer, get.clone()));
        assert!(futures_util::poll!(&mut read).is_pending());
        release.send(()).unwrap();
        worker.await.unwrap();
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        if close {
            ref_server::ops::close_session(&hub, &s).await;
            assert!(call(&hub, &owner, get.clone()).await["image"] == json!(private_jpeg()));
        } else {
            call(&hub, &owner, undo_request(&s, None)).await;
        }
        assert!(matches!(read.await, Err(e) if e.code.is_none()));
        assert!(matches!(handle(&hub, &observer, get).await, Err(e) if e.code.is_none()));
    }
}

#[tokio::test]
async fn before_rejects_withdrawn_tail() {
    use ref_server::api::handle;
    use ref_server::ops::{close_session, get_or_load, persist};
    use ref_server::session::user_message;

    let (_mock, hub, _, s) =
        run_turn(Arc::new(|_, _| Reply::Text("ok".into())), "observer-tail").await;
    let owner = hello_conn(&hub);
    let observer = hello_conn(&hub);
    observer.lock().readonly = true;
    let human = |text: &str| user_message(MessageSource::Human, text.into(), vec![]);
    let prefix = human("prefix");
    let summary = user_message(MessageSource::Compaction, "summary".into(), vec![]);
    let hidden = user_message(
        MessageSource::Human,
        "withdrawn".into(),
        vec![ImageData::new("image/png", PNG_BASE64)],
    );
    let tail = human("tail");
    s.lock().messages = vec![
        human("first"),
        prefix.clone(),
        summary,
        hidden.clone(),
        tail.clone(),
    ];
    persist(&hub, &s);
    assert!(hub.store.flush().is_ok());
    {
        let mut st = s.lock();
        st.window_start_seq = 2;
        st.messages.drain(..2);
    }
    let page = |before: Option<String>| Request::Messages {
        session_id: s.id.clone(),
        start_seq: before.is_none().then_some(0),
        end_seq: None,
        before,
        limit: None,
    };
    let mut range = std::pin::pin!(handle(&hub, &observer, page(None)));
    assert!(futures_util::poll!(&mut range).is_pending());
    // Stage the interval between truncation and asynchronous disk catch-up.
    s.lock().messages.truncate(1);
    for conn in [&owner, &observer] {
        let first = call(&hub, conn, page(Some(prefix.id.clone()))).await;
        assert!(first["start_seq"] == 0 && first["end_seq"] == 1);
        let stale = page(Some(tail.id.clone()));
        assert!(handle(&hub, conn, stale).await.is_err());
        let image = Request::GetImage {
            session_id: s.id.clone(),
            image_id: ref_proto::image_id(&hidden.id, 1, 0),
        };
        assert!(matches!(handle(&hub, conn, image).await, Err(e) if e.code.is_none()));
    }
    assert!(range.await.is_err());
    close_session(&hub, &s).await;
    let reopened = get_or_load(&hub, &s.id)
        .await
        .unwrap_or_else(|_| panic!("reopen"));
    assert!(!Arc::ptr_eq(&s, &reopened));
    let all = call(&hub, &owner, page(None)).await;
    assert!(all["end_seq"] == 3 && !all.to_string().contains("withdrawn"));
}

#[tokio::test]
async fn observer_cannot_preview_config_reset() {
    let (running, url, dir) = start_server(-1).await;
    let (mut old, _) = tokio_tungstenite::connect_async(url.as_str())
        .await
        .unwrap();
    let mut hello = hello_req(&dir, Some(FULL_TOKEN), vec![]);
    if let Request::Hello { version, .. } = &mut hello {
        *version = 7;
    }
    send(&mut old, 1, hello).await;
    let (ok, _, _, code) = response_coded(&mut old, 1, &mut vec![]).await;
    assert!(!ok);
    assert_eq!(code.as_deref(), Some(ref_proto::ERR_PROTOCOL_MISMATCH));

    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    send(&mut ws, 1, hello_req(&dir, Some(OBSERVER_TOKEN), vec![])).await;
    assert!(response_coded(&mut ws, 1, &mut vec![]).await.0);
    for req in [
        Request::GetConfigFiles {
            file: None,
            cwd: None,
        },
        Request::PreviewConfigReset {
            file: "ref.json".into(),
            expected_revision: "test".into(),
            content: "{}".into(),
            release_ids: vec![],
            target: ref_proto::ResetTarget::All,
        },
    ] {
        send(&mut ws, 2, req).await;
        let (ok, _, _, code) = response_coded(&mut ws, 2, &mut vec![]).await;
        assert!(!ok);
        assert_eq!(code.as_deref(), Some(ERR_READ_ONLY));
    }
    running.hub.shutdown.cancel();
    running.task.await.unwrap();
}

// Use an empty writable config root and a counting loopback endpoint. A wrongly
// dispatched subscription can actually issue a GET; never use the system proxy.
async fn config_server() -> (ref_server::Running, String, std::path::PathBuf, Mock) {
    let http = mock(Arc::new(|_, _| Reply::Status(200, "{}".into()))).await;
    let dir = temp_dir("observer-config");
    let root = dir.join("config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&root)
            .unwrap();
    }
    #[cfg(not(unix))]
    std::fs::create_dir(&root).unwrap();
    let mut cfg = config(&http.url);
    cfg.proxy = ref_config::ProxyConfig::Direct;
    let mut opts = hub_options(cfg, &dir);
    opts.config_dir = Some(root.clone());
    opts.is_mock = true; // Even a regressed ApplyUpdate must not contact an updater.
    let (auth, _) = ref_server::ws::resolve_hosts(&["127.0.0.1".into()], FULL_TOKEN.into());
    let auth = auth.with_observer_token(Some(OBSERVER_TOKEN.into()));
    let running = ref_server::start(opts, "127.0.0.1", 0, auth).await.unwrap();
    let url = format!("ws://{}/", running.addr);
    (running, url, root, http)
}

async fn expect_closed(ws: &mut Ws) {
    let next = tokio::time::timeout(TIMEOUT, ws.next()).await.unwrap();
    assert!(matches!(next, None | Some(Err(_) | Ok(WsMsg::Close(_)))));
}

#[tokio::test]
async fn old_control_is_control_only() {
    let (running, url, root, http) = config_server().await;
    let proto = ref_proto::PROTOCOL_VERSION;
    let hello = |name: &str, protocol| {
        let mut req = hello_req(&root, Some(FULL_TOKEN), vec![]);
        if let Request::Hello {
            client, version, ..
        } = &mut req
        {
            *client = name.into();
            *version = protocol;
        }
        req
    };
    // The query observer cannot use a control name and a full hello token to get in.
    for (name, token) in [
        ("PRIVATE_CLIENT", FULL_TOKEN),
        ("ref-server-cli", OBSERVER_TOKEN),
    ] {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("{url}?token={token}"))
            .await
            .unwrap();
        send(&mut ws, 1, hello(name, proto - 1)).await;
        let (ok, _, error, code) = response_coded(&mut ws, 1, &mut vec![]).await;
        assert!(!ok && !error.unwrap().contains("PRIVATE_"));
        assert_eq!(code.as_deref(), Some(ref_proto::ERR_PROTOCOL_MISMATCH));
        expect_closed(&mut ws).await;
    }

    let (mut ws, _) = tokio_tungstenite::connect_async(url.as_str())
        .await
        .unwrap();
    send(&mut ws, 1, hello("ref-server-cli", proto - 1)).await;
    assert!(response_coded(&mut ws, 1, &mut vec![]).await.0);
    let mut events = vec![];
    for req in [
        Request::SetConfigSubscription {
            file: "ref.json".into(),
            subscription: Some(ref_proto::ConfigSubscriptionInput {
                name: None,
                url: format!("{}/PRIVATE_URL", http.url),
                auto_update: false,
                interval_minutes: 60,
                update_on_startup: None,
            }),
            cwd: None,
            expected_revision: None,
        },
        Request::SaveConfigFile {
            file: "ref.json".into(),
            content: r#"{"PRIVATE_KEY":1}"#.into(),
            cwd: None,
            expected_revision: None,
            release_ids: vec![],
        },
        Request::PreviewConfigReset {
            file: "ref.json".into(),
            expected_revision: "PRIVATE_REV".into(),
            content: "{}".into(),
            release_ids: vec![],
            target: ref_proto::ResetTarget::All,
        },
        Request::GetImage {
            session_id: "PRIVATE_SESSION".into(),
            image_id: format!("message:m0:{}", "a".repeat(64)),
        },
        Request::ApplyUpdate {
            tag: None,
            include_prerelease: None,
        },
        hello("ref-server-cli", proto),
        Request::Ping,
    ] {
        send(&mut ws, 2, req).await;
        let (ok, result, error, code) = response_coded(&mut ws, 2, &mut events).await;
        assert!(!ok && result.is_null());
        assert_eq!(code.as_deref(), Some(ref_proto::ERR_PROTOCOL_MISMATCH));
        assert!(!error.unwrap().contains("PRIVATE_"));
    }
    send(&mut ws, 3, Request::ListSessions).await;
    assert!(response_coded(&mut ws, 3, &mut events).await.0);
    assert!(
        events
            .iter()
            .all(|f| matches!(f, ServerFrame::Sessions { .. }))
    );
    assert_eq!(http.count(), 0);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);

    // The exception is per connection, not a policy on all control clients.
    let (mut current, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    send(&mut current, 1, hello("ref-server-cli", proto)).await;
    assert!(response_coded(&mut current, 1, &mut vec![]).await.0);
    send(&mut current, 2, Request::Ping).await;
    assert!(response_coded(&mut current, 2, &mut vec![]).await.0);
    assert!(!running.hub.shutdown.is_cancelled());
    send(&mut ws, 4, Request::Shutdown).await;
    tokio::time::timeout(TIMEOUT, running.task)
        .await
        .unwrap()
        .unwrap();
    assert!(running.hub.shutdown.is_cancelled());
}

#[tokio::test]
async fn bad_reset_frame_is_private() {
    let (running, url, root, http) = config_server().await;
    let bad = json!({
        "id": 2, "op": "preview_config_reset", "file": "PRIVATE_FILE.json",
        "expected_revision": "PRIVATE_REV", "content": "PRIVATE_BODY", "release_ids": [],
        "target": {"kind": "PRIVATE_KIND"}
    });
    let (mut first, _) = tokio_tungstenite::connect_async(url.as_str())
        .await
        .unwrap();
    first.send(WsMsg::text(bad.to_string())).await.unwrap();
    let (ok, result, error, _) = response_coded(&mut first, 2, &mut vec![]).await;
    assert!(!ok && result.is_null() && !error.unwrap().contains("PRIVATE_"));
    expect_closed(&mut first).await;

    let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    send(&mut ws, 1, hello_req(&root, Some(FULL_TOKEN), vec![])).await;
    assert!(response_coded(&mut ws, 1, &mut vec![]).await.0);
    let mut events = vec![];
    for target in [
        bad["target"].clone(),
        json!({"kind":"all", "PRIVATE_KEY":1}),
    ] {
        let mut frame = bad.clone();
        frame["target"] = target;
        ws.send(WsMsg::text(frame.to_string())).await.unwrap();
        let (ok, result, error, code) = response_coded(&mut ws, 2, &mut events).await;
        assert!(!ok && result.is_null());
        assert_eq!(code.as_deref(), Some(ref_proto::ERR_INVALID_RESET));
        assert!(error.as_deref() == Some("Invalid reset target."));
    }
    let other = json!({"id": 3, "op": "PRIVATE_OP", "url": format!("{}/PRIVATE_URL", http.url)});
    for text in [
        other.to_string(),
        r#"{"id":3,"op":"PRIVATE_OP","op":"preview_config_reset"}"#.into(),
    ] {
        ws.send(WsMsg::text(text)).await.unwrap();
        let (ok, result, error, code) = response_coded(&mut ws, 3, &mut events).await;
        assert!(!ok && result.is_null() && code.is_none());
        assert!(error.as_deref() == Some("Invalid request."));
    }

    let mut no_id = bad;
    no_id.as_object_mut().unwrap().remove("id");
    ws.send(WsMsg::text(no_id.to_string())).await.unwrap();
    ws.send(WsMsg::text(r#"{"id":"PRIVATE_ID","op":"PRIVATE_OP"}"#))
        .await
        .unwrap();
    // Ping drains the preceding errors and proves the authenticated socket survived.
    send(&mut ws, 4, Request::Ping).await;
    assert!(response_coded(&mut ws, 4, &mut events).await.0);
    let mut toasts = vec![];
    for frame in &events {
        match frame {
            ServerFrame::Sessions { .. } => {}
            ServerFrame::Toast {
                level: ToastLevel::Error,
                text,
            } => toasts.push(text.as_str()),
            _ => panic!("unexpected broadcast or reply"),
        }
    }
    assert!(toasts == ["Invalid reset target.", "Invalid frame."]);
    assert_eq!(http.count(), 0);
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    running.hub.shutdown.cancel();
    running.task.await.unwrap();
}

#[tokio::test]
async fn auth_classifies_full_observer_invalid_and_prevents_escalation() {
    let (_r, url, work) = start_server(-1).await;

    // Invalid query token rejected before upgrade.
    assert!(
        tokio_tungstenite::connect_async(format!("{url}?token=wrong"))
            .await
            .is_err()
    );

    // Invalid Hello token rejected.
    let (mut bad_ws, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
    send(&mut bad_ws, 1, hello_req(&work, Some("wrong"), vec![])).await;
    let (ok, _, _, _) = response_coded(&mut bad_ws, 1, &mut Vec::new()).await;
    assert!(!ok);

    // Full token via query -> readonly absent, cwd populated.
    let (mut full_ws, _) = tokio_tungstenite::connect_async(format!("{url}?token={FULL_TOKEN}"))
        .await
        .unwrap();
    send(&mut full_ws, 1, hello_req(&work, None, vec![])).await;
    let (ok, res, _, _) = response_coded(&mut full_ws, 1, &mut Vec::new()).await;
    assert!(ok);
    assert!(res.get("readonly").is_none());
    assert!(res["cwd"] == work.to_string_lossy().as_ref());

    // Observer token via Hello.token -> readonly: true, cwd: "", instance: null.
    let (mut obs_hello_ws, _) = tokio_tungstenite::connect_async(url.clone()).await.unwrap();
    send(
        &mut obs_hello_ws,
        1,
        hello_req(&work, Some(OBSERVER_TOKEN), vec![NotifyKind::TurnDone]),
    )
    .await;
    let (ok, res, _, _) = response_coded(&mut obs_hello_ws, 1, &mut Vec::new()).await;
    assert!(ok);
    assert!(res["readonly"] == true);
    assert!(res["cwd"] == "");
    assert!(res["instance"] == Value::Null);

    // Observer token via ?token= MUST NOT escalate even if Hello.token presents FULL_TOKEN!
    let (mut obs_query_ws, _) =
        tokio_tungstenite::connect_async(format!("{url}?token={OBSERVER_TOKEN}"))
            .await
            .unwrap();
    send(
        &mut obs_query_ws,
        1,
        hello_req(&work, Some(FULL_TOKEN), vec![NotifyKind::TurnDone]),
    )
    .await;
    let (ok, res, _, _) = response_coded(&mut obs_query_ws, 1, &mut Vec::new()).await;
    assert!(ok);
    assert!(res["readonly"] == true);
    assert!(res["cwd"] == "");
    assert!(res["instance"] == Value::Null);

    // Verify privilege escalation actually failed by calling CreateSession.
    send(
        &mut obs_query_ws,
        2,
        Request::CreateSession {
            cwd: work.to_string_lossy().into(),
            agent: None,
            model: None,
            name: None,
            goal: None,
        },
    )
    .await;
    let (ok, _, _, code) = response_coded(&mut obs_query_ws, 2, &mut Vec::new()).await;
    assert!(!ok);
    assert_eq!(code.as_deref(), Some(ERR_READ_ONLY));
}

#[tokio::test]
async fn observer_enforces_strict_allowlist_and_live_only_attach_messages_image() {
    let (r, url, work) = start_server(-1).await;

    // Owner creates a live session with an image message and a closed history session with an image.
    let (mut owner, _) = tokio_tungstenite::connect_async(format!("{url}?token={FULL_TOKEN}"))
        .await
        .unwrap();
    send(&mut owner, 1, hello_req(&work, None, vec![])).await;
    assert!(response_coded(&mut owner, 1, &mut Vec::new()).await.0);

    let live_s = session(&r.hub, &work, "live-obs", BUILD).await;
    let img_msg = ref_server::session::user_message(
        MessageSource::Human,
        "look at image".into(),
        vec![ImageData::new("image/png", PNG_BASE64)],
    );
    let live_img_id = ref_proto::image_id(&img_msg.id, 1, 0);
    {
        let mut st = live_s.lock();
        st.messages.push(img_msg);
    }
    ref_server::ops::persist(&r.hub, &live_s);

    let closed_s = session(&r.hub, &work, "closed-obs", BUILD).await;
    let closed_id = closed_s.id.clone();
    let closed_msg = ref_server::session::user_message(
        MessageSource::Human,
        "closed image".into(),
        vec![ImageData::new("image/png", PNG_BASE64)],
    );
    let closed_img_id = ref_proto::image_id(&closed_msg.id, 1, 0);
    {
        let mut st = closed_s.lock();
        st.messages.push(closed_msg);
    }
    ref_server::ops::close_session(&r.hub, &closed_s).await;
    assert!(r.hub.session(&closed_id).is_none());

    // Connect observer.
    let (mut obs, _) = tokio_tungstenite::connect_async(format!("{url}?token={OBSERVER_TOKEN}"))
        .await
        .unwrap();
    send(&mut obs, 1, hello_req(&work, None, vec![])).await;
    assert!(response_coded(&mut obs, 1, &mut Vec::new()).await.0);

    // Allowed ops: Ping, ListSessions, WatchAll, Attach(live), Messages(live), GetImage(live), Detach.
    send(&mut obs, 2, Request::Ping).await;
    assert!(response_coded(&mut obs, 2, &mut Vec::new()).await.0);

    send(&mut obs, 3, Request::ListSessions).await;
    let (ok, res, _, _) = response_coded(&mut obs, 3, &mut Vec::new()).await;
    assert!(ok);
    assert_eq!(res["sessions"].as_array().unwrap().len(), 1);

    send(&mut obs, 4, Request::WatchAll { enabled: true }).await;
    assert!(response_coded(&mut obs, 4, &mut Vec::new()).await.0);

    // Even when observer asks for foreground: true, server forces foreground=false and attached==0.
    send(
        &mut obs,
        5,
        Request::Attach {
            session_id: live_s.id.clone(),
            foreground: true,
            limit: None,
            goal: None,
        },
    )
    .await;
    let (ok, res, _, _) = response_coded(&mut obs, 5, &mut Vec::new()).await;
    assert!(ok);
    assert_eq!(res["snapshot"]["info"]["attached"], 0);
    assert_eq!(live_s.info().attached, 0);

    send(
        &mut obs,
        6,
        Request::Messages {
            session_id: live_s.id.clone(),
            before: None,
            start_seq: Some(0),
            end_seq: Some(10),
            limit: Some(10),
        },
    )
    .await;
    let (ok, res, _, _) = response_coded(&mut obs, 6, &mut Vec::new()).await;
    assert!(ok);
    assert_eq!(res["messages"].as_array().unwrap().len(), 1);

    send(
        &mut obs,
        7,
        Request::GetImage {
            session_id: live_s.id.clone(),
            image_id: live_img_id,
        },
    )
    .await;
    let (ok, res, _, _) = response_coded(&mut obs, 7, &mut Vec::new()).await;
    assert!(ok);
    assert!(res["image"]["data"] == PNG_BASE64);

    // Live events stream to observer.
    prompt(&r.hub, &live_s, "hello from owner");
    wait_idle(&live_s).await;
    send(&mut obs, 8, Request::Ping).await;
    let mut streamed = Vec::new();
    assert!(response_coded(&mut obs, 8, &mut streamed).await.0);
    assert!(
        streamed.iter().any(|f| matches!(
            f,
            ServerFrame::Event {
                session_id,
                event: SessionEvent::Message { .. }
            } if session_id == &live_s.id
        )),
        "observer did not receive live session events"
    );

    send(
        &mut obs,
        9,
        Request::Detach {
            session_id: live_s.id.clone(),
        },
    )
    .await;
    assert!(response_coded(&mut obs, 9, &mut Vec::new()).await.0);
    assert_eq!(live_s.info().attached, 0);

    // Closed history session MUST NOT be loadable via Attach, Messages, or GetImage.
    send(
        &mut obs,
        10,
        Request::Attach {
            session_id: closed_id.clone(),
            foreground: false,
            limit: None,
            goal: None,
        },
    )
    .await;
    assert!(!response_coded(&mut obs, 10, &mut Vec::new()).await.0);
    assert!(r.hub.session(&closed_id).is_none());

    send(
        &mut obs,
        11,
        Request::Messages {
            session_id: closed_id.clone(),
            before: None,
            start_seq: Some(0),
            end_seq: Some(10),
            limit: Some(10),
        },
    )
    .await;
    assert!(!response_coded(&mut obs, 11, &mut Vec::new()).await.0);

    send(
        &mut obs,
        12,
        Request::GetImage {
            session_id: closed_id.clone(),
            image_id: closed_img_id,
        },
    )
    .await;
    assert!(!response_coded(&mut obs, 12, &mut Vec::new()).await.0);

    // Forbidden RPCs all fail with ERR_READ_ONLY.
    let forbidden = vec![
        Request::Prompt {
            session_id: live_s.id.clone(),
            text: "hi".into(),
            images: vec![],
        },
        Request::Abort {
            session_id: live_s.id.clone(),
        },
        Request::Shell {
            session_id: live_s.id.clone(),
            command: "echo hi".into(),
        },
        Request::CreateSession {
            cwd: work.to_string_lossy().into(),
            agent: None,
            model: None,
            name: None,
            goal: None,
        },
        Request::Close {
            session_id: live_s.id.clone(),
        },
        Request::Delete {
            session_id: live_s.id.clone(),
        },
        Request::ListHistory {
            cwd: None,
            limit: None,
            offset: None,
            exclude_live: None,
            creator: None,
            query: None,
        },
        Request::GetConfig { cwd: None },
        Request::ListDirs {
            path: ".".into(),
            cwd: None,
            include_files: false,
        },
        Request::ListFiles {
            cwd: work.to_string_lossy().into(),
            query: "".into(),
            limit: None,
        },
        Request::ListBinaries {
            query: "".into(),
            limit: None,
        },
        Request::CompleteShell {
            cwd: work.to_string_lossy().into(),
            line: "git".into(),
            cursor: None,
            limit: None,
        },
        Request::SetNotify {
            kinds: vec![NotifyKind::TurnDone],
        },
        Request::SetFocus {
            focused: true,
            sessions: vec![live_s.id.clone()],
        },
        Request::ListGroups,
        Request::GetUpdateStatus,
        Request::CheckUpdate {
            force: None,
            include_prerelease: None,
        },
        Request::ApplyUpdate {
            tag: None,
            include_prerelease: None,
        },
        Request::Shutdown,
    ];
    for (idx, req) in forbidden.into_iter().enumerate() {
        let id = 100 + idx as u64;
        send(&mut obs, id, req).await;
        let (ok, _, _, code) = response_coded(&mut obs, id, &mut Vec::new()).await;
        assert!(!ok, "request {id} should have been rejected");
        assert_eq!(code.as_deref(), Some(ERR_READ_ONLY), "request {id}");
    }
    assert!(!r.hub.shutdown.is_cancelled());
}

#[tokio::test]
async fn observer_does_not_receive_non_observer_broadcasts_or_suppress_owner_notify() {
    let m = mock(Arc::new(|_, _| Reply::Text("done".into()))).await;
    let (hub, work) = hub(config(&m.url), "obs-broadcasts");
    let s = session(&hub, &work, MAIN_SESSION, BUILD).await;

    let owner = hello_conn(&hub);
    owner.lock().notify.insert(NotifyKind::TurnDone);

    let observer = hello_conn(&hub);
    // Populate focused/shown via SetFocus before marking readonly so we can verify notify.rs
    // skips readonly connections and never lets an observer suppress owner Notify.
    ref_server::api::handle(
        &hub,
        &observer,
        Request::SetFocus {
            focused: true,
            sessions: vec![s.id.clone()],
        },
    )
    .await
    .unwrap_or_else(|_| panic!("initial focus failed"));
    {
        let mut st = observer.lock();
        st.readonly = true;
        st.frontend = false;
        st.notify.insert(NotifyKind::TurnDone);
    }
    let set_focus_err = ref_server::api::handle(
        &hub,
        &observer,
        Request::SetFocus {
            focused: true,
            sessions: vec![s.id.clone()],
        },
    )
    .await;
    assert!(matches!(set_focus_err, Err(e) if e.code == Some(ERR_READ_ONLY)));

    hub.toast(ToastLevel::Warn, "secret toast");
    let status = hub.update.status_for(true);
    hub.broadcast_update_status(&status);
    hub.broadcast_update_applying("0.1.0".into(), "0.2.0".into(), true);
    hub.broadcast_history_changed(None, Some(0));

    prompt(&hub, &s, "go");
    wait_idle(&s).await;

    let obs_frames = observer.out.drain();
    assert!(
        !obs_frames.iter().any(|f| matches!(
            f,
            ServerFrame::Toast { .. }
                | ServerFrame::ConfigChanged { .. }
                | ServerFrame::GroupsChanged { .. }
                | ServerFrame::HistoryChanged { .. }
                | ServerFrame::UpdateStatus { .. }
                | ServerFrame::UpdateApplying { .. }
                | ServerFrame::Notify { .. }
        )),
        "observer received restricted broadcast"
    );

    let owner_frames = owner.out.drain();
    assert!(
        owner_frames.iter().any(|f| matches!(
            f,
            ServerFrame::Notify {
                notify_kind: NotifyKind::TurnDone,
                ..
            }
        )),
        "owner notify was suppressed or missing"
    );
    assert!(
        owner_frames
            .iter()
            .any(|f| matches!(f, ServerFrame::Toast { .. })),
        "owner should still receive toast"
    );
}

#[tokio::test]
async fn observer_does_not_keep_server_alive_when_idle_timeout_is_zero() {
    let (r, url, work) = start_server(0).await;

    // Connecting only an observer does NOT arm or keep idle shutdown alive.
    let (mut obs, _) = tokio_tungstenite::connect_async(format!("{url}?token={OBSERVER_TOKEN}"))
        .await
        .unwrap();
    send(&mut obs, 1, hello_req(&work, None, vec![])).await;
    assert!(response_coded(&mut obs, 1, &mut Vec::new()).await.0);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!r.hub.shutdown.is_cancelled());

    // A full frontend connects, then disconnects while the observer is STILL connected.
    // Server must shut down immediately!
    let (mut full, _) = tokio_tungstenite::connect_async(format!("{url}?token={FULL_TOKEN}"))
        .await
        .unwrap();
    send(&mut full, 1, hello_req(&work, None, vec![])).await;
    assert!(response_coded(&mut full, 1, &mut Vec::new()).await.0);
    let _ = full.close(None).await;
    drop(full);

    let hub = r.hub.clone();
    wait_until(
        "shutdown with observer still connected",
        Duration::from_secs(5),
        move || hub.shutdown.is_cancelled(),
    )
    .await;
    drop(obs);
}

#[tokio::test]
async fn ref_server_binary_auto_creates_distinct_full_and_observer_tokens() {
    use std::io::ErrorKind;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::time::{Instant, timeout_at};

    const POLL: Duration = Duration::from_millis(10);
    const HEADER_LIMIT: usize = 8 * 1024;
    const HEADER_END: &[u8] = b"\r\n\r\n";
    const INDEX_GET: &str = "GET /index.json HTTP/1.1";
    const NOT_FOUND: &[u8] =
        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    fn checked<T, E>(result: Result<T, E>, code: &'static str) -> T {
        result.unwrap_or_else(|_| panic!("{code}"))
    }

    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(Some(_))) {
                return;
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    struct DirGuard(Option<std::path::PathBuf>);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            if let Some(dir) = &self.0 {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }

    async fn read_index_get(socket: &mut TcpStream, addr: SocketAddr) {
        let mut buf = [0; HEADER_LIMIT];
        let mut used = 0;
        let head = loop {
            assert!(used < buf.len(), "B01");
            let n = checked(socket.read(&mut buf[used..]).await, "B02");
            assert!(n > 0, "B03");
            used += n;
            let end = buf[..used]
                .windows(HEADER_END.len())
                .position(|w| w == HEADER_END);
            if let Some(end) = end {
                assert!(end + HEADER_END.len() == used, "B04");
                break checked(std::str::from_utf8(&buf[..end]), "B05");
            }
        };

        let mut lines = head.split("\r\n");
        assert!(lines.next() == Some(INDEX_GET), "B06");
        let mut host = None;
        for line in lines {
            let (name, value) = line.split_once(':').expect("B07");
            assert!(
                value.bytes().all(|b| b.is_ascii_graphic() || b == b' '),
                "B08"
            );
            // Cold GET only: no credentials, validators or body framing.
            match name.to_ascii_lowercase().as_str() {
                "host" => assert!(host.replace(value.trim()).is_none(), "B09"),
                "accept" | "accept-encoding" | "user-agent" => {}
                _ => panic!("B10"),
            }
        }
        assert!(host == Some(addr.to_string().as_str()), "B11");
    }

    async fn update_status(ws: &mut Ws, id: u64) -> ref_proto::UpdateStatusInfo {
        send(ws, id, Request::GetUpdateStatus).await;
        let (ok, mut res, _, _) = response_coded(ws, id, &mut Vec::new()).await;
        assert!(ok, "B12");
        let raw = res.get_mut("status").expect("B13");
        // Serde also accepts a missing Option as None.
        for field in ["checked_at", "latest_tag", "latest_version", "latest_url"] {
            assert!(raw.get(field).is_some(), "B14");
        }
        let status: ref_proto::UpdateStatusInfo =
            checked(serde_json::from_value(raw.take()), "B15");
        assert!(status.latest_tag.is_none(), "B16");
        assert!(status.latest_version.is_none(), "B17");
        assert!(status.latest_url.is_none(), "B18");
        assert!(!status.has_update && status.downloaded_bytes == 0, "B19");
        status
    }

    async fn check_startup(ws: &mut Ws, mut socket: TcpStream, addr: SocketAddr) {
        read_index_get(&mut socket, addr).await;
        // Hold the response until the same frontend has observed the cold state.
        let mut id = 2;
        assert!(update_status(ws, id).await.checked_at.is_none(), "B20");
        checked(socket.write_all(NOT_FOUND).await, "B21");
        checked(socket.shutdown().await, "B22");
        // Reject a body or pipelined request even if it arrived in a later segment.
        assert!(matches!(socket.read(&mut [0]).await, Ok(0)), "B23");

        loop {
            id += 1;
            if let Some(ts) = update_status(ws, id).await.checked_at {
                assert!(ts > 0, "B24");
                return;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    let dir = temp_dir("bin-auto-tokens");
    // The root must contain neither cached state nor a configuration/subscription store.
    assert!(checked(dir.read_dir(), "B25").next().is_none(), "B26");
    let mut dir_guard = DirGuard(Some(dir.clone()));
    let state_dir = dir.join("state");
    let data_dir = dir.join("data");
    let config_dir = dir.join("config");
    let tmp_dir = dir.join("tmp");
    let work = dir.join("work");
    for path in [&config_dir, &tmp_dir, &work] {
        checked(std::fs::create_dir(path), "B27");
    }
    // Stop project config discovery here even for an in-tree Cargo target.
    checked(std::fs::create_dir(dir.join(".git")), "B28");

    let loopback = (ref_proto::LOOPBACK_V4, 0);
    let updates = checked(TcpListener::bind(loopback).await, "B29");
    let addr = checked(updates.local_addr(), "B30");
    let ws_bind = checked(std::net::TcpListener::bind(loopback), "B31");
    let port = checked(ws_bind.local_addr(), "B32").port();
    assert!(port != addr.port(), "B33");
    drop(ws_bind);

    let mut child = ChildGuard(checked(
        std::process::Command::new(env!("CARGO_BIN_EXE_ref-server"))
            .current_dir(&work)
            .args(["--port", &port.to_string(), "--idle-timeout", "-1"])
            .env_remove("REF_OBSERVER_TOKEN")
            .env_remove("REF_DUMP_REQUESTS")
            .env("REF_UPDATE_API_BASE", format!("http://{addr}"))
            .env("REF_STATE_DIR", &state_dir)
            .env("REF_DATA_DIR", &data_dir)
            .env("XDG_CONFIG_HOME", &config_dir)
            .env("TMPDIR", &tmp_dir)
            .env("TEMP", &tmp_dir)
            .env("TMP", &tmp_dir)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn(),
        "B34",
    ));

    let deadline = Instant::now() + TIMEOUT;
    let inst_path = state_dir
        .join("instances")
        .join(format!("{}.json", child.0.id()));
    let ready = async {
        let info: ref_proto::InstanceInfo = loop {
            assert!(matches!(child.0.try_wait(), Ok(None)), "B35");
            match std::fs::read(&inst_path) {
                Ok(raw) => break checked(serde_json::from_slice(&raw), "B36"),
                Err(e) if e.kind() == ErrorKind::NotFound => tokio::time::sleep(POLL).await,
                Err(_) => panic!("B37"),
            }
        };
        assert!(info.pid == child.0.id(), "B38");
        assert!(
            info.bind == ref_proto::LOOPBACK_V4 && info.port == port,
            "B39"
        );
        let (socket, peer) = checked(updates.accept().await, "B40");
        assert!(peer.ip().is_loopback(), "B41");
        assert!(matches!(child.0.try_wait(), Ok(None)), "B35");
        (info, socket)
    };
    let (info, socket) = checked(timeout_at(deadline, ready).await, "B42");

    let is_32_hex = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
    assert!(is_32_hex(&info.token), "B43");
    let obs = info.observer_token.as_deref().expect("B44");
    assert!(is_32_hex(obs), "B45");
    assert!(obs != info.token, "B46");

    let exercise = async {
        let url = format!("ws://127.0.0.1:{port}/");
        let (mut full_ws, _) = checked(tokio_tungstenite::connect_async(url.as_str()).await, "B47");
        send(&mut full_ws, 1, hello_req(&work, Some(&info.token), vec![])).await;
        let (ok, res, _, _) = response_coded(&mut full_ws, 1, &mut Vec::new()).await;
        assert!(ok && res.get("readonly").is_none(), "B48");
        assert!(
            res["cwd"].as_str() == Some(work.to_string_lossy().as_ref()),
            "B49"
        );
        check_startup(&mut full_ws, socket, addr).await;

        let (mut obs_ws, _) = checked(tokio_tungstenite::connect_async(url).await, "B50");
        send(&mut obs_ws, 1, hello_req(&work, Some(obs), vec![])).await;
        let (ok, res, _, _) = response_coded(&mut obs_ws, 1, &mut Vec::new()).await;
        assert!(ok && res["readonly"].as_bool() == Some(true), "B51");
        assert!(res["cwd"] == "", "B51");

        send(
            &mut obs_ws,
            2,
            Request::CreateSession {
                cwd: work.to_string_lossy().into(),
                agent: None,
                model: None,
                name: None,
                goal: None,
            },
        )
        .await;
        let (ok, _, _, code) = response_coded(&mut obs_ws, 2, &mut Vec::new()).await;
        assert!(!ok && code.as_deref() == Some(ERR_READ_ONLY), "B52");
    };
    tokio::select! {
        biased;
        _ = updates.accept() => panic!("B53"),
        result = timeout_at(deadline, exercise) => checked(result, "B54"),
    }
    assert!(Instant::now() < deadline, "B54");

    assert!(matches!(child.0.try_wait(), Ok(None)), "B55");
    checked(child.0.kill(), "B56");
    let status = checked(child.0.wait(), "B57");
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert!(status.signal() == Some(libc::SIGKILL), "B58");
    }
    #[cfg(windows)]
    {
        const CHILD_KILL_EXIT_CODE: i32 = 1;
        assert!(status.code() == Some(CHILD_KILL_EXIT_CODE), "B59");
    }
    drop(child);

    // Check the nonblocking accept queue again after the child can no longer connect.
    let listener = checked(updates.into_std(), "B60");
    assert!(
        matches!(listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock),
        "B61"
    );
    drop(listener);
    checked(std::fs::remove_dir_all(&dir), "B62");
    dir_guard.0 = None;
    assert!(matches!(dir.try_exists(), Ok(false)), "B63");
}
