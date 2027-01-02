//! End-to-end tests for global `/api/image/v1/` delivery, Cookie auth, and role isolation.

mod common;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use common::*;
use futures_util::SinkExt as _;
use reqwest::{RequestBuilder, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

const GIF: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\
    \0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
const GIF2: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\xff\0\0\0\0\0,\
    \0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
const STORED: &str = "message:0:0";
const GOAL: &str = "message:g:0";
const OWNER_KEY: &str = "owner-image-integration-key-1234";
const OBSERVER_KEY: &str = "observer-image-integration-key-5678";

fn markdown() -> String {
    format!("message:m0:{}", "a".repeat(64))
}

async fn start(env: &Env, options: &[&str]) -> (Web, TcpListener) {
    let listener = TcpListener::bind((LOOPBACK, 0)).await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let mut args = vec!["--server", &url];
    args.extend_from_slice(options);
    (env.start(&args).await, listener)
}

struct Tab {
    page: Channel,
    backend: Ws,
}

impl Tab {
    async fn open(web: &Web, listener: &TcpListener) -> Self {
        Self::open_as(web, listener, &web.key, false).await
    }

    async fn open_as(web: &Web, listener: &TcpListener, key: &str, readonly: bool) -> Self {
        let accept = async {
            let stream = listener.accept().await.unwrap().0;
            tokio_tungstenite::accept_async(TestStream::Plain(stream))
                .await
                .unwrap()
        };
        let sign_in = async {
            let ws = web.try_ws(Some(web.origin()), None).await.unwrap();
            Channel::sign_in(ws, key).await.unwrap()
        };
        let (page, backend) = tokio::join!(sign_in, tokio::time::timeout(STEP_TIMEOUT, accept));
        assert_eq!(page.info["image_get_v1"], true);
        let mut tab = Self {
            page,
            backend: backend.unwrap(),
        };
        tab.request(json!({
            "op": "hello", "id": 1, "client": "web", "version": ref_proto::PROTOCOL_VERSION,
            "cwd": "/", "token": null
        }))
        .await;
        let hello_res = if readonly {
            json!({"readonly": true})
        } else {
            json!({})
        };
        tab.send(json!({"kind": "response", "id": 1, "ok": true, "result": hello_res}))
            .await;
        assert_eq!(tab.receive().await["ok"], true);
        tab
    }

    async fn request(&mut self, frame: Value) {
        self.page.send_text(&frame.to_string()).await;
        let upstream: Value = serde_json::from_str(&next_text(&mut self.backend).await).unwrap();
        assert_eq!(upstream["id"], frame["id"]);
        assert_eq!(upstream["op"], frame["op"]);
        assert_eq!(upstream["image_id"], frame["image_id"]);
        assert!(upstream.get("web_retry").is_none());
    }

    async fn ask(&mut self, id: u64, image: &str, retry: bool) {
        let mut req = json!({
            "op": "get_image", "id": id, "session_id": "session", "image_id": image
        });
        if retry {
            req["web_retry"] = true.into();
        }
        self.request(req).await;
    }

    async fn send(&mut self, frame: Value) {
        self.backend
            .send(Message::text(frame.to_string()))
            .await
            .unwrap();
    }

    async fn answer(&mut self, id: u64, bytes: &[u8], resource: Option<&str>) {
        let mut result = json!({"image": {"mime": "image/gif", "data": STANDARD.encode(bytes)}});
        if let Some(variant) = resource {
            result["resource"] = json!(variant);
        }
        self.send(json!({"kind": "response", "id": id, "ok": true, "result": result}))
            .await;
    }

    async fn receive(&mut self) -> Value {
        let text = self.page.next_text().await;
        assert!(!text.contains("\"data\""));
        assert!(!text.contains(&STANDARD.encode(GIF)));
        serde_json::from_str(&text).unwrap()
    }

    async fn link(
        &mut self,
        id: u64,
        image: &str,
        bytes: &[u8],
        retry: bool,
        resource: Option<&str>,
    ) -> Link {
        self.ask(id, image, retry).await;
        self.answer(id, bytes, resource).await;
        let frame = self.receive().await;
        assert_eq!(frame["id"], id);
        assert_eq!(frame["ok"], true);
        Link::from_result(&frame["result"], bytes.len())
    }

    async fn reject(&mut self, id: u64, code: &str, expected: &str) {
        self.send(json!({
            "kind": "response", "id": id, "ok": false,
            "code": code, "error": "sensitive-source-path"
        }))
        .await;
        let denied = self.receive().await;
        assert_eq!(denied["id"], id);
        assert_eq!(denied["ok"], false);
        assert_eq!(denied["code"], expected);
        assert!(denied["result"].is_null());
        assert!(!denied.to_string().contains("sensitive-source-path"));
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    object: String,
    bind: String,
    size: usize,
    mime: String,
    stable: bool,
}

impl Link {
    fn from_result(result: &Value, size: usize) -> Self {
        assert_eq!(result.as_object().unwrap().len(), 1);
        let link: Self = serde_json::from_value(result["image"].clone())
            .unwrap_or_else(|_| panic!("invalid image link: {result}"));
        for hex in [&link.object, &link.bind] {
            assert_eq!(hex.len(), 64);
            assert!(hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        }
        assert_eq!(link.mime, "image/gif");
        assert_eq!(link.size, size);
        link
    }

    fn path(&self) -> String {
        format!("/api/image/v1/{}", self.object)
    }

    async fn bind(&self, web: &Web) -> String {
        let response = web
            .http
            .post(web.url("/api/image/v1/bind"))
            .header("Origin", web.origin())
            .json(&json!({"bind": self.bind}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 204);
        let headers = response.headers();
        assert_eq!(headers["cache-control"], "no-store");
        assert!(!headers.contains_key("access-control-allow-origin"));
        let set = headers["set-cookie"].to_str().unwrap();
        let pair = set.split(';').next().unwrap();
        let value = pair.strip_prefix("ref_img=").unwrap();
        assert_eq!(value.len(), 64);
        assert_ne!(value, self.bind);
        assert!(set.contains("; Path=/api/image/v1/;"));
        for flag in ["HttpOnly", "SameSite=Strict", "Max-Age=86400"] {
            assert!(
                set.split("; ").any(|s| s == flag),
                "missing {flag} in {set}"
            );
        }
        assert_eq!(set.contains("; Secure"), web.tls);
        assert!(!set.to_ascii_lowercase().contains("domain="));
        pair.to_owned()
    }

    fn get(&self, web: &Web, cookie: &str) -> RequestBuilder {
        web.http.get(web.url(&self.path())).header("Cookie", cookie)
    }

    fn export_get(&self, web: &Web, cookie: &str) -> RequestBuilder {
        self.get(web, cookie)
            .header("X-Ref-Image-Export", "1")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "same-origin")
            .header("Sec-Fetch-Dest", "empty")
    }
}

async fn assert_denied(req: RequestBuilder) {
    let response = req.send().await.unwrap();
    assert_eq!(response.status(), 404);
    let headers = response.headers();
    assert_eq!(headers["cache-control"], "no-store");
    for forbidden in [
        "etag",
        "set-cookie",
        "location",
        "access-control-allow-origin",
    ] {
        assert!(!headers.contains_key(forbidden));
    }
    assert!(response.bytes().await.unwrap().is_empty());
}

fn check_headers(response: &Response, stable: bool) -> String {
    let headers = response.headers();
    let policy = if stable {
        "private, max-age=604800, immutable"
    } else {
        "private, no-store"
    };
    assert_eq!(headers["cache-control"], policy);
    assert_eq!(headers["vary"], "Cookie");
    assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(!headers.contains_key("access-control-allow-origin"));
    let tag = headers["etag"].to_str().unwrap();
    assert!(tag.starts_with('"') && tag.ends_with('"'));
    assert_eq!(tag.len(), 66);
    tag.to_owned()
}

fn check_export_headers(response: &Response) {
    let headers = response.headers();
    assert_eq!(headers["cache-control"], "private, no-store");
    assert_eq!(headers["vary"], "Cookie");
    assert_eq!(headers["cross-origin-resource-policy"], "same-origin");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    assert!(headers.contains_key("content-security-policy"));
    assert!(!headers.contains_key("access-control-allow-origin"));
    assert!(!headers.contains_key("etag"));
}

#[tokio::test]
async fn global_url_reuse_across_tabs_etag_and_non_stable_retries() {
    let env = Env::new("img-global");
    let (web, listener) = start(&env, &[]).await;

    let mut tab1 = Tab::open(&web, &listener).await;
    let first = tab1.link(2, STORED, GIF, false, Some("original-v1")).await;
    assert!(first.stable);
    let cookie = first.bind(&web).await;
    // One-time bind code cannot be reused.
    assert_denied(
        web.http
            .post(web.url("/api/image/v1/bind"))
            .header("Origin", web.origin())
            .json(&json!({"bind": first.bind})),
    )
    .await;

    let res = first.get(&web, &cookie).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "image/gif");
    let etag = check_headers(&res, true);
    assert_eq!(res.bytes().await.unwrap().as_ref(), GIF);

    // Conditional GET returns 304 Not Modified.
    let cond = first
        .get(&web, &cookie)
        .header("If-None-Match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(cond.status(), 304);
    assert_eq!(check_headers(&cond, true), etag);
    assert!(cond.bytes().await.unwrap().is_empty());

    // A second tab gets the exact same global URL and works with the existing cookie even after
    // tab1 closes.
    let mut tab2 = Tab::open(&web, &listener).await;
    let second = tab2.link(2, GOAL, GIF, false, None).await;
    assert!(second.stable);
    assert_eq!(second.object, first.object);
    drop(tab1);
    let after_close = second.get(&web, &cookie).send().await.unwrap();
    assert_eq!(after_close.status(), 200);
    assert_eq!(after_close.bytes().await.unwrap().as_ref(), GIF);

    // Explicit retry and markdown previews produce non-stable random URLs with private, no-store.
    let retried = tab2.link(3, STORED, GIF, true, Some("original-v1")).await;
    assert!(!retried.stable);
    assert_ne!(retried.object, first.object);
    let retry_res = retried.get(&web, &cookie).send().await.unwrap();
    assert_eq!(retry_res.status(), 200);
    check_headers(&retry_res, false);
    assert_eq!(retry_res.bytes().await.unwrap().as_ref(), GIF);

    let md = tab2.link(4, &markdown(), GIF2, false, None).await;
    assert!(!md.stable);
    let md_res = md.get(&web, &cookie).send().await.unwrap();
    assert_eq!(md_res.status(), 200);
    check_headers(&md_res, false);
    assert_eq!(md_res.bytes().await.unwrap().as_ref(), GIF2);

    // Upstream errors preserve known codes without leaking raw upstream error text.
    tab2.ask(5, STORED, false).await;
    tab2.reject(5, "attachment_missing", "attachment_missing")
        .await;
    tab2.ask(6, STORED, false).await;
    tab2.reject(6, "unknown_internal", "preview_unavailable")
        .await;
}

#[tokio::test]
async fn cookie_auth_security_and_role_isolation() {
    let env = Env::new("img-roles");
    let (web, listener) = start(
        &env,
        &[
            "--key",
            OWNER_KEY,
            "--observer-key",
            OBSERVER_KEY,
            "--token",
            "full-upstream-token",
            "--observer-token",
            "obs-upstream-token",
        ],
    )
    .await;

    let mut owner = Tab::open_as(&web, &listener, OWNER_KEY, false).await;
    let mut observer = Tab::open_as(&web, &listener, OBSERVER_KEY, true).await;

    let owner_link = owner.link(2, STORED, GIF, false, Some("original-v1")).await;
    let obs_link = observer
        .link(2, STORED, GIF, false, Some("observer-v1"))
        .await;
    assert_ne!(owner_link.object, obs_link.object);

    let owner_cookie = owner_link.bind(&web).await;
    let obs_cookie = obs_link.bind(&web).await;

    // Owner cookie can access both owner and observer objects.
    let owner_ok = owner_link.get(&web, &owner_cookie).send().await.unwrap();
    assert_eq!(owner_ok.status(), 200);
    let obs_by_owner = obs_link.get(&web, &owner_cookie).send().await.unwrap();
    assert_eq!(obs_by_owner.status(), 200);

    // Observer cookie can access observer objects, never owner-only objects.
    let obs_ok = obs_link.get(&web, &obs_cookie).send().await.unwrap();
    assert_eq!(obs_ok.status(), 200);
    assert_denied(owner_link.get(&web, &obs_cookie)).await;

    // Unauthenticated, wrong method, Range, navigate, cross-origin, and bad paths all return 404.
    assert_denied(web.http.get(web.url(&owner_link.path()))).await;
    let head_req = web
        .http
        .head(web.url(&owner_link.path()))
        .header("Cookie", &owner_cookie);
    assert_denied(head_req).await;
    let get_bind = web
        .http
        .get(web.url("/api/image/v1/bind"))
        .header("Cookie", &owner_cookie);
    assert_denied(get_bind).await;
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("Range", "bytes=0-1"),
    )
    .await;
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("Sec-Fetch-Mode", "navigate"),
    )
    .await;
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("Origin", "http://evil.example"),
    )
    .await;
    assert_denied(
        web.http
            .get(web.url(&format!("{}?x=1", owner_link.path())))
            .header("Cookie", &owner_cookie),
    )
    .await;
    let get_logout = web
        .http
        .get(web.url("/api/image/v1/logout"))
        .header("Cookie", &owner_cookie);
    assert_denied(get_logout).await;

    // Rebinding with the same (origin, role) reuses the existing cookie value for HTTP cache hits.
    let owner_link_2 = owner.link(3, GOAL, GIF2, false, None).await;
    let rebind = web
        .http
        .post(web.url("/api/image/v1/bind"))
        .header("Origin", web.origin())
        .header("Cookie", &owner_cookie)
        .json(&json!({"bind": owner_link_2.bind}))
        .send()
        .await
        .unwrap();
    assert_eq!(rebind.status(), 204);
    let reused = rebind.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    assert_eq!(reused, owner_cookie);

    // Switching role (owner -> observer) revokes the old owner cookie immediately.
    let obs_link_2 = observer
        .link(3, STORED, GIF, false, Some("observer-v1"))
        .await;
    let switched = web
        .http
        .post(web.url("/api/image/v1/bind"))
        .header("Origin", web.origin())
        .header("Cookie", &owner_cookie)
        .json(&json!({"bind": obs_link_2.bind}))
        .send()
        .await
        .unwrap();
    assert_eq!(switched.status(), 204);
    let switched_cookie = switched.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert_ne!(switched_cookie, owner_cookie);
    assert_denied(owner_link.get(&web, &owner_cookie)).await;
    let switched_ok = obs_link_2.get(&web, &switched_cookie).send().await.unwrap();
    assert_eq!(switched_ok.status(), 200);

    // POST /api/image/v1/logout revokes the token server-side and clears the browser Cookie.
    let logged_out = web
        .http
        .post(web.url("/api/image/v1/logout"))
        .header("Origin", web.origin())
        .header("Cookie", &switched_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(logged_out.status(), 204);
    assert_eq!(logged_out.headers()["cache-control"], "no-store");
    assert_eq!(
        logged_out.headers()["set-cookie"],
        "ref_img=; Path=/api/image/v1/; HttpOnly; SameSite=Strict; Max-Age=0"
    );
    assert_denied(obs_link_2.get(&web, &switched_cookie)).await;
}

#[tokio::test]
async fn tls_bind_sets_secure_cookie_and_enforces_https_origin() {
    let env = Env::new("img-tls");
    let (web, listener) = start(&env, &["--host", "0.0.0.0"]).await;
    assert!(web.tls);

    let mut tab = Tab::open(&web, &listener).await;
    let link = tab.link(2, STORED, GIF, false, Some("original-v1")).await;

    // Plain http:// Origin is rejected on a TLS listener.
    let http_origin = web.origin().replacen("https://", "http://", 1);
    assert_denied(
        web.http
            .post(web.url("/api/image/v1/bind"))
            .header("Origin", http_origin)
            .json(&json!({"bind": link.bind})),
    )
    .await;

    let cookie = link.bind(&web).await;
    let res = link.get(&web, &cookie).send().await.unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.bytes().await.unwrap().as_ref(), GIF);

    let logged_out = web
        .http
        .post(web.url("/api/image/v1/logout"))
        .header("Origin", web.origin())
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(logged_out.status(), 204);
    assert_eq!(
        logged_out.headers()["set-cookie"],
        "ref_img=; Path=/api/image/v1/; HttpOnly; SameSite=Strict; Max-Age=0; Secure"
    );
    assert_denied(link.get(&web, &cookie)).await;
}

#[tokio::test]
async fn export_get_security_and_role_isolation() {
    let env = Env::new("img-export");
    let (web, listener) = start(
        &env,
        &[
            "--key",
            OWNER_KEY,
            "--observer-key",
            OBSERVER_KEY,
            "--token",
            "full-upstream-token",
            "--observer-token",
            "obs-upstream-token",
        ],
    )
    .await;

    let mut owner = Tab::open_as(&web, &listener, OWNER_KEY, false).await;
    let mut observer = Tab::open_as(&web, &listener, OBSERVER_KEY, true).await;

    let owner_link = owner.link(2, STORED, GIF, false, Some("original-v1")).await;
    let obs_link = observer
        .link(2, STORED, GIF2, false, Some("observer-v1"))
        .await;
    assert_ne!(owner_link.object, obs_link.object);

    let owner_cookie = owner_link.bind(&web).await;
    let obs_cookie = obs_link.bind(&web).await;

    // Normal GET keeps ETag and 304 semantics.
    let normal = owner_link.get(&web, &owner_cookie).send().await.unwrap();
    assert_eq!(normal.status(), 200);
    let etag = check_headers(&normal, true);
    let normal_bytes = normal.bytes().await.unwrap();
    assert_eq!(normal_bytes.as_ref(), GIF);

    let cond = owner_link
        .get(&web, &owner_cookie)
        .header("If-None-Match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(cond.status(), 304);

    // Explicit export GET returns exact same bytes with no-store and ignores If-None-Match.
    let exported = owner_link
        .export_get(&web, &owner_cookie)
        .header("If-None-Match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(exported.status(), 200);
    assert_eq!(exported.headers()["content-type"], "image/gif");
    check_export_headers(&exported);
    assert_eq!(exported.bytes().await.unwrap(), normal_bytes);

    // Matching Origin header is allowed on export GET.
    let with_origin = owner_link
        .export_get(&web, &owner_cookie)
        .header("Origin", web.origin())
        .send()
        .await
        .unwrap();
    assert_eq!(with_origin.status(), 200);
    check_export_headers(&with_origin);
    assert_eq!(with_origin.bytes().await.unwrap().as_ref(), GIF);

    // Role isolation: owner can export both; observer can export observer only, never owner.
    let req = obs_link.export_get(&web, &owner_cookie);
    let owner_reads_obs = req.send().await.unwrap();
    assert_eq!(owner_reads_obs.status(), 200);
    check_export_headers(&owner_reads_obs);
    assert_eq!(owner_reads_obs.bytes().await.unwrap().as_ref(), GIF2);

    let req = obs_link.export_get(&web, &obs_cookie);
    let obs_reads_obs = req.send().await.unwrap();
    assert_eq!(obs_reads_obs.status(), 200);
    check_export_headers(&obs_reads_obs);
    assert_eq!(obs_reads_obs.bytes().await.unwrap().as_ref(), GIF2);

    assert_denied(owner_link.export_get(&web, &obs_cookie)).await;

    // Plain GET without X-Ref-Image-Export still rejects Sec-Fetch-Dest: empty.
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "same-origin")
            .header("Sec-Fetch-Dest", "empty"),
    )
    .await;

    // Missing, wrong, duplicated, cross-site, Origin-mismatched, Range, HEAD, and unauthenticated
    // export requests are all denied uniformly with 404 no-store.
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("X-Ref-Image-Export", "1"),
    )
    .await;
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("X-Ref-Image-Export", "0")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "same-origin")
            .header("Sec-Fetch-Dest", "empty"),
    )
    .await;
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("X-Ref-Image-Export", "1")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "no-cors")
            .header("Sec-Fetch-Dest", "image"),
    )
    .await;
    assert_denied(
        owner_link
            .export_get(&web, &owner_cookie)
            .header("X-Ref-Image-Export", "1"),
    )
    .await;
    assert_denied(
        owner_link
            .export_get(&web, &owner_cookie)
            .header("Sec-Fetch-Site", "same-origin"),
    )
    .await;
    assert_denied(
        owner_link
            .export_get(&web, &owner_cookie)
            .header("Sec-Fetch-Mode", "same-origin"),
    )
    .await;
    assert_denied(
        owner_link
            .export_get(&web, &owner_cookie)
            .header("Sec-Fetch-Dest", "empty"),
    )
    .await;
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("X-Ref-Image-Export", "1")
            .header("Sec-Fetch-Site", "cross-site")
            .header("Sec-Fetch-Mode", "same-origin")
            .header("Sec-Fetch-Dest", "empty"),
    )
    .await;
    assert_denied(
        owner_link
            .get(&web, &owner_cookie)
            .header("X-Ref-Image-Export", "1")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty"),
    )
    .await;
    assert_denied(
        owner_link
            .export_get(&web, &owner_cookie)
            .header("Origin", "http://evil.example"),
    )
    .await;
    assert_denied(
        owner_link
            .export_get(&web, &owner_cookie)
            .header("Range", "bytes=0-1"),
    )
    .await;
    assert_denied(
        web.http
            .head(web.url(&owner_link.path()))
            .header("Cookie", &owner_cookie)
            .header("X-Ref-Image-Export", "1")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "same-origin")
            .header("Sec-Fetch-Dest", "empty"),
    )
    .await;
    assert_denied(
        web.http
            .get(web.url(&owner_link.path()))
            .header("X-Ref-Image-Export", "1")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "same-origin")
            .header("Sec-Fetch-Dest", "empty"),
    )
    .await;
    assert_denied(
        web.http
            .post(web.url("/api/image/v1/logout"))
            .header("Origin", web.origin())
            .header("Cookie", &owner_cookie)
            .header("X-Ref-Image-Export", "1")
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "same-origin")
            .header("Sec-Fetch-Dest", "empty"),
    )
    .await;

    // After logout, both normal GET and export GET are denied.
    let logged_out = web
        .http
        .post(web.url("/api/image/v1/logout"))
        .header("Origin", web.origin())
        .header("Cookie", &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(logged_out.status(), 204);
    assert_denied(owner_link.get(&web, &owner_cookie)).await;
    assert_denied(owner_link.export_get(&web, &owner_cookie)).await;
}
