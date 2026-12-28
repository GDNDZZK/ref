use super::*;
use crate::markdown_preview::tests::sample;
use serde_json::json;
use std::cell::RefCell;
use std::collections::VecDeque;
use tokio_tungstenite::tungstenite::http::Response as HttpResponse;

const ORIGIN: &str = "https://files.example.org/item?secret=a%2Fb&x=1";

#[derive(Default)]
struct Mock {
    dns: RefCell<Vec<String>>,
    answers: RefCell<VecDeque<Vec<SocketAddr>>>,
    requests: RefCell<Vec<(String, Vec<SocketAddr>)>>,
    replies: RefCell<VecDeque<Result<Response>>>,
}

impl Mock {
    fn redirect(&self, status: u16, location: &str) {
        let response = HttpResponse::builder()
            .status(status)
            .header(LOCATION, location)
            .header("set-cookie", "secret=never")
            .body(Vec::<u8>::new())
            .unwrap();
        self.replies.borrow_mut().push_back(Ok(response.into()));
    }

    async fn run(&self, config: &Config) -> Result<Vec<u8>> {
        follow(
            parse(ORIGIN)?,
            ORIGIN.into(),
            config,
            "build",
            self,
            async || Ok(()),
        )
        .await
    }
}

impl Transport for Mock {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>> {
        self.dns.borrow_mut().push(host.into());
        Ok(self
            .answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| vec![SocketAddr::new("1.1.1.1".parse().unwrap(), port)]))
    }

    async fn send(&self, request: Request, pinned: &[SocketAddr]) -> Result<Response> {
        assert_eq!(request.method(), reqwest::Method::GET);
        assert!(request.headers().is_empty());
        self.requests
            .borrow_mut()
            .push((request.url().to_string(), pinned.to_vec()));
        self.replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected GET")
    }
}

#[tokio::test]
async fn https_policy() {
    assert_eq!(parse("https://files.example.org./item"), Err(Permission));
    for bad in [
        "https://@site.org",
        "https://user:pass@x.org",
        "https://a.org\\x",
        "http://site.org",
    ] {
        assert_eq!(parse(bad), Err(Permission));
    }
    for host in [
        "localhost",
        "db.local.",
        "dev.internal",
        "test.invalid",
        "a.home.arpa",
    ] {
        assert_eq!(validate_host(host), Err(Permission));
    }
    for addr in [
        "0.0.0.0",
        "127.0.0.1",
        "10.0.0.1",
        "172.20.0.1",
        "192.168.0.1",
        "169.254.169.254",
        "168.63.129.16",
        "100.100.100.200",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "fc00::1",
        "fe80::1",
        "ff00::1",
        "2001:db8::1",
        "2002::1",
        "64:ff9b::1",
    ] {
        assert!(!public(addr.parse().unwrap()), "{addr}");
    }
    let mock = Mock::default();
    for raw in [
        "https://1.1.1.1:8443/a#test",
        "https://[2606:4700:4700::1111]:8443/a",
    ] {
        let url = parse(raw).unwrap();
        assert!(url.fragment().is_none());
        assert_eq!(addresses(&url, &mock).await.unwrap()[0].port(), 8443);
    }
    assert!(mock.dns.borrow().is_empty());
    let proxy = ProxyConfig::Custom("http://proxy.example.org".into());
    assert_eq!(direct(&parse(ORIGIN).unwrap(), &proxy), Err(Permission));
}

#[tokio::test]
async fn cdn_redirects_revalidate_each_hop() {
    let mut config = Config {
        proxy: ProxyConfig::Direct,
        ..Default::default()
    };
    let mock = Mock::default();
    mock.redirect(302, "/next");
    mock.redirect(307, "//cdn.example.org/img?sig=a%2Fb&k=2");
    mock.redirect(308, "https://store.example.org:8443/raw?token=x");
    let jpeg = sample(image::ImageFormat::Jpeg);
    let response = HttpResponse::builder()
        .header("content-type", "application/octet-stream")
        .header(
            "content-disposition",
            "attachment; filename*=UTF-8''image.jpg",
        )
        .body(jpeg.clone())
        .unwrap();
    mock.replies.borrow_mut().push_back(Ok(response.into()));
    let bytes = mock.run(&config).await.unwrap();
    assert_eq!(bytes, jpeg);
    let image = crate::markdown_preview::decode::decode_preview(&bytes, false).unwrap();
    assert_eq!(image.mime, "image/jpeg");
    assert_eq!(mock.dns.borrow().len(), 4);
    {
        let calls = mock.requests.borrow();
        assert_eq!(calls[0].0, ORIGIN);
        assert_eq!(calls[1].0, "https://files.example.org/next");
        assert_eq!(calls[2].0, "https://cdn.example.org/img?sig=a%2Fb&k=2");
        assert_eq!(calls[3].1, ["1.1.1.1:8443".parse::<SocketAddr>().unwrap()]);
    }
    for (next, expected) in [
        (ORIGIN, Redirect),
        ("http://example.org", Redirect),
        ("https://169.254.169.254", Permission),
        ("https://[::1]/", Permission),
        ("https://localhost/", Permission),
        ("file:///tmp", Redirect),
    ] {
        let mock = Mock::default();
        mock.redirect(301, next);
        assert_eq!(mock.run(&config).await, Err(expected));
        assert_eq!(mock.requests.borrow().len(), 1);
    }
    let mock = Mock::default();
    mock.redirect(303, "./second");
    let first = "1.1.1.1:443".parse().unwrap();
    mock.answers
        .borrow_mut()
        .extend([vec![first], vec![first, "[::1]:443".parse().unwrap()]]);
    assert_eq!(mock.run(&config).await, Err(Permission));
    assert_eq!(mock.dns.borrow().len(), 2);
    assert_eq!(mock.requests.borrow().len(), 1);
    for error in [Unavailable, Timeout] {
        let mock = Mock::default();
        mock.replies.borrow_mut().push_back(Err(error));
        assert_eq!(mock.run(&config).await, Err(error));
    }
    for action in ["deny", "ask"] {
        let mock = Mock::default();
        mock.redirect(307, "https://cdn.example.org/a");
        let rules = json!({"webfetch":{"https://cdn.example.org/*":action}});
        config.permission = ref_config::PermissionRules::from_value(&rules).0;
        assert_eq!(mock.run(&config).await, Err(Permission));
        assert_eq!(mock.dns.borrow().len(), 1);
        assert_eq!(mock.requests.borrow().len(), 1);
    }
}

#[tokio::test]
async fn oversized_transfer_without_length() {
    let chunks = futures_util::stream::iter([Ok::<_, std::io::Error>(vec![0u8; MAX_BYTES + 1])]);
    let body = reqwest::Body::wrap_stream(chunks);
    let response = HttpResponse::new(body).into();
    assert_eq!(read_response(response).await, Err(Limit));
}

#[tokio::test]
async fn revoked_context_and_denied_origins_issue_no_get() {
    use crate::markdown_preview::PreviewError::Unbound;
    use std::cell::Cell;

    let mut cfg = Config {
        proxy: ProxyConfig::Direct,
        ..Default::default()
    };
    for stop in 1..=3 {
        let mock = Mock::default();
        let checks = Cell::new(0);
        let recheck = || {
            checks.set(checks.get() + 1);
            std::future::ready(if checks.get() == stop {
                Err(Unbound)
            } else {
                Ok(())
            })
        };
        let url = parse(ORIGIN).unwrap();
        let result = follow(url, ORIGIN.into(), &cfg, "build", &mock, recheck).await;
        assert_eq!(result, Err(Unbound));
        assert_eq!(mock.dns.borrow().len(), usize::from(stop == 3));
        assert!(mock.requests.borrow().is_empty());
    }
    for action in ["deny", "ask"] {
        let mock = Mock::default();
        let rules = json!({"webfetch":action});
        cfg.permission = ref_config::PermissionRules::from_value(&rules).0;
        assert_eq!(mock.run(&cfg).await, Err(Permission));
        assert!(mock.dns.borrow().is_empty());
        assert!(mock.requests.borrow().is_empty());
    }
}

#[tokio::test]
async fn redirect_limit_and_slow_stream() {
    let cfg = Config {
        proxy: ProxyConfig::Direct,
        ..Default::default()
    };
    let mock = Mock::default();
    for i in 0..=MAX_REDIRECTS {
        mock.redirect(302, &format!("/hop{i}"));
    }
    assert_eq!(mock.run(&cfg).await, Err(Redirect));
    assert_eq!(mock.requests.borrow().len(), MAX_REDIRECTS + 1);
    let stream = futures_util::stream::pending::<std::io::Result<Vec<u8>>>();
    let body = reqwest::Body::wrap_stream(stream);
    let response = HttpResponse::new(body).into();
    mock.replies.borrow_mut().push_back(Ok(response));
    let result = with_deadline(Duration::from_millis(250), mock.run(&cfg)).await;
    assert_eq!(result, Err(Timeout));
    assert!(mock.replies.borrow().is_empty());
}
