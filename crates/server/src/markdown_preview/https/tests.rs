use super::*;
use crate::markdown_preview::tests::sample;
use serde_json::json;
use std::cell::RefCell;
use std::collections::VecDeque;
use tokio_tungstenite::tungstenite::http::Response as HttpResponse;

const ORIGIN: &str = "https://files.example.org/item?secret=a%2Fb&x=1";

type ProxiedCall = (String, ProxySpec, Option<Vec<SocketAddr>>);

#[derive(Default)]
struct Mock {
    dns: RefCell<Vec<String>>,
    answers: RefCell<VecDeque<Vec<SocketAddr>>>,
    requests: RefCell<Vec<(String, Vec<SocketAddr>)>>,
    proxied_requests: RefCell<Vec<ProxiedCall>>,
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
        self.run_url(ORIGIN, config).await
    }

    async fn run_url(&self, raw: &str, config: &Config) -> Result<Vec<u8>> {
        let url = parse(raw)?;
        let ok = async || Ok(());
        follow(url, raw.into(), config, "build", self, ok).await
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

    async fn send_proxied(
        &self,
        request: Request,
        proxy: &ProxySpec,
        pinned: Option<&[SocketAddr]>,
    ) -> Result<Response> {
        assert_eq!(request.method(), reqwest::Method::GET);
        assert!(request.headers().is_empty());
        let url = request.url().to_string();
        let addrs = pinned.map(ToOwned::to_owned);
        let call = (url, proxy.clone(), addrs);
        self.proxied_requests.borrow_mut().push(call);
        self.replies
            .borrow_mut()
            .pop_front()
            .expect("unexpected proxied GET")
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
    let origin = parse(ORIGIN).unwrap();
    let pinned = ["1.1.1.1:443".parse().unwrap()];
    assert_eq!(
        resolve_route(&origin, &ProxyConfig::Direct),
        Ok(Route::Direct)
    );
    for (custom, local_dns, has_http_auth) in [
        ("http://proxy.example.org", false, false),
        ("https://user:pass@proxy.example.org:8443", false, true),
        ("http://user%40org:p%40ss@proxy.example.org:8080", false, true),
        ("socks4a://127.0.0.1:1080", false, false),
        ("socks5h://127.0.0.1:1080", false, false),
        ("socks5h://alice:s3%25cr%3Aet@[::1]:1080", false, false),
        ("socks4://127.0.0.1", true, false),
        ("socks5://127.0.0.1:1080", true, false),
    ] {
        let proxy = ProxyConfig::Custom(custom.into());
        let Route::Proxy(spec) = resolve_route(&origin, &proxy).unwrap() else {
            panic!("expected proxied route for {custom}");
        };
        assert_eq!(spec.uses_local_dns(), local_dns, "{custom}");
        assert_eq!(spec.http_auth.is_some(), has_http_auth, "{custom}");
        if local_dns {
            assert_eq!(spec.url.port(), Some(1080), "{custom}");
            let err = proxied_client(&origin, &spec, None).unwrap_err();
            assert_eq!(err, Permission);
            assert!(proxied_client(&origin, &spec, Some(&pinned)).is_ok());
        } else {
            assert!(proxied_client(&origin, &spec, None).is_ok());
        }
    }
    for bad in [
        "ftp://proxy.example.org",
        "socks5h://proxy%20name:1080",
        "socks5h://代理.example.org:1080",
        "socks5://user:pass@bad%2ehost:1080",
        "http://proxy.example.org:8080#frag",
    ] {
        assert!(crate::http::validate_proxy_url(bad).is_err(), "{bad}");
        let proxy = ProxyConfig::Custom(bad.into());
        assert_eq!(resolve_route(&origin, &proxy), Err(Permission), "{bad}");
    }
    assert_eq!(
        resolve_route(&origin, &ProxyConfig::Invalid("bad proxy".into())),
        Err(Permission)
    );
    let desktop = SystemProxy {
        http: None,
        https: Some("http://127.0.0.1:7890".into()),
        all: None,
        no_proxy: Vec::new(),
    };
    let intercept = desktop_proxy_intercept(&origin, &desktop).unwrap();
    let spec = ProxySpec::from_intercept(intercept, &origin).unwrap();
    assert!(proxied_client(&origin, &spec, None).is_ok());
    let all_desktop = SystemProxy {
        http: None,
        https: None,
        all: Some("socks5h://127.0.0.1:1080".into()),
        no_proxy: Vec::new(),
    };
    let intercept = desktop_proxy_intercept(&origin, &all_desktop).unwrap();
    let spec = ProxySpec::from_intercept(intercept, &origin).unwrap();
    assert!(proxied_client(&origin, &spec, None).is_ok());
    let http_only = SystemProxy {
        http: Some("http://127.0.0.1:7890".into()),
        https: None,
        all: None,
        no_proxy: Vec::new(),
    };
    assert!(desktop_proxy_intercept(&origin, &http_only).is_none());
    let bypassed = SystemProxy {
        http: None,
        https: Some("http://127.0.0.1:7890".into()),
        all: None,
        no_proxy: vec!["*.example.org".into()],
    };
    assert!(desktop_proxy_intercept(&origin, &bypassed).is_none());
}

#[tokio::test]
async fn custom_proxy_allows_https_and_preserves_guards() {
    use crate::markdown_preview::PreviewError::Unbound;
    use std::cell::Cell;

    let proxy = ProxyConfig::Custom("http://127.0.0.1:7890".into());
    let mut config = Config {
        proxy: proxy.clone(),
        ..Default::default()
    };

    let mock = Mock::default();
    mock.redirect(302, "/next");
    mock.redirect(307, "//cdn.example.org/img?sig=a%2Fb&k=2");
    mock.redirect(308, "https://store.example.org:8443/raw?token=x");
    let jpeg = sample(image::ImageFormat::Jpeg);
    let response = HttpResponse::builder()
        .header("content-type", "application/octet-stream")
        .body(jpeg.clone())
        .unwrap();
    mock.replies.borrow_mut().push_back(Ok(response.into()));
    let bytes = mock.run(&config).await.unwrap();
    assert_eq!(bytes, jpeg);
    assert!(mock.dns.borrow().is_empty());
    assert!(mock.requests.borrow().is_empty());
    let origin = parse(ORIGIN).unwrap();
    let Route::Proxy(expected_spec) = resolve_route(&origin, &proxy).unwrap() else {
        panic!("expected proxied route");
    };
    {
        let calls = mock.proxied_requests.borrow();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].0, ORIGIN);
        assert_eq!(calls[1].0, "https://files.example.org/next");
        assert_eq!(calls[2].0, "https://cdn.example.org/img?sig=a%2Fb&k=2");
        assert_eq!(calls[3].0, "https://store.example.org:8443/raw?token=x");
        for (_, used, pin) in calls.iter() {
            assert_eq!(used, &expected_spec);
            assert!(pin.is_none());
        }
    }

    for public_ip in [
        "https://1.1.1.1/img.png",
        "https://[2606:4700:4700::1111]:8443/img.png",
    ] {
        let mock = Mock::default();
        let response = HttpResponse::builder().body(jpeg.clone()).unwrap();
        mock.replies.borrow_mut().push_back(Ok(response.into()));
        assert_eq!(mock.run_url(public_ip, &config).await.unwrap(), jpeg);
        assert!(mock.dns.borrow().is_empty());
        assert!(mock.requests.borrow().is_empty());
        assert_eq!(mock.proxied_requests.borrow().len(), 1);
    }

    for blocked in [
        "https://localhost/img.png",
        "https://printer.local/img.png",
        "https://svc.internal/img.png",
        "https://127.0.0.1/img.png",
        "https://169.254.169.254/latest/meta-data",
        "https://[::1]/img.png",
        "https://10.0.0.1/img.png",
    ] {
        let mock = Mock::default();
        assert_eq!(mock.run_url(blocked, &config).await, Err(Permission));
        assert!(mock.dns.borrow().is_empty());
        assert!(mock.requests.borrow().is_empty());
        assert!(mock.proxied_requests.borrow().is_empty());
    }

    for (next, expected) in [
        (ORIGIN, Redirect),
        ("http://example.org/img.png", Redirect),
        ("file:///tmp/img.png", Redirect),
        ("https://localhost/", Permission),
        ("https://printer.local/", Permission),
        ("https://127.0.0.1/", Permission),
        ("https://169.254.169.254/", Permission),
        ("https://[::1]/", Permission),
    ] {
        let mock = Mock::default();
        mock.redirect(301, next);
        assert_eq!(mock.run(&config).await, Err(expected));
        assert!(mock.dns.borrow().is_empty());
        assert!(mock.requests.borrow().is_empty());
        assert_eq!(mock.proxied_requests.borrow().len(), 1);
    }

    for invalid_proxy in [
        ProxyConfig::Invalid("invalid proxy".into()),
        ProxyConfig::Custom("ftp://proxy.example.org".into()),
        ProxyConfig::Custom("socks5h://proxy%20name:1080".into()),
        ProxyConfig::Custom("socks5h://代理.example.org:1080".into()),
    ] {
        let bad_cfg = Config {
            proxy: invalid_proxy,
            ..Default::default()
        };
        let mock = Mock::default();
        assert_eq!(mock.run(&bad_cfg).await, Err(Permission));
        assert!(mock.dns.borrow().is_empty());
        assert!(mock.requests.borrow().is_empty());
        assert!(mock.proxied_requests.borrow().is_empty());
    }

    for stop in 1..=2 {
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
        let result = follow(url, ORIGIN.into(), &config, "build", &mock, recheck).await;
        assert_eq!(result, Err(Unbound));
        assert!(mock.dns.borrow().is_empty());
        assert!(mock.requests.borrow().is_empty());
        assert!(mock.proxied_requests.borrow().is_empty());
    }

    for action in ["deny", "ask"] {
        let mock = Mock::default();
        let rules = json!({"webfetch": action});
        config.permission = ref_config::PermissionRules::from_value(&rules).0;
        assert_eq!(mock.run(&config).await, Err(Permission));
        assert!(mock.dns.borrow().is_empty());
        assert!(mock.requests.borrow().is_empty());
        assert!(mock.proxied_requests.borrow().is_empty());

        let mock = Mock::default();
        mock.redirect(307, "https://cdn.example.org/a");
        let rules = json!({"webfetch": {"https://cdn.example.org/*": action}});
        config.permission = ref_config::PermissionRules::from_value(&rules).0;
        assert_eq!(mock.run(&config).await, Err(Permission));
        assert!(mock.dns.borrow().is_empty());
        assert!(mock.requests.borrow().is_empty());
        assert_eq!(mock.proxied_requests.borrow().len(), 1);
    }
}

#[tokio::test]
async fn local_dns_socks_proxy_validates_and_pins_public_ips() {
    let jpeg = sample(image::ImageFormat::Jpeg);
    for raw_proxy in ["socks5://127.0.0.1:1080", "socks4://127.0.0.1:1080"] {
        let config = Config {
            proxy: ProxyConfig::Custom(raw_proxy.into()),
            ..Default::default()
        };

        let public_addr: SocketAddr = "1.1.1.1:443".parse().unwrap();
        let lan_addr: SocketAddr = "192.168.1.1:443".parse().unwrap();
        for private in [
            vec!["127.0.0.1:443".parse().unwrap()],
            vec!["10.0.0.1:443".parse().unwrap()],
            vec!["169.254.169.254:443".parse().unwrap()],
            vec!["[::1]:443".parse().unwrap()],
            vec![public_addr, lan_addr],
        ] {
            let mock = Mock::default();
            mock.answers.borrow_mut().push_back(private);
            assert_eq!(mock.run(&config).await, Err(Permission));
            assert_eq!(mock.dns.borrow().len(), 1);
            assert!(mock.requests.borrow().is_empty());
            assert!(mock.proxied_requests.borrow().is_empty());
        }

        let mock = Mock::default();
        mock.answers.borrow_mut().push_back(vec![public_addr]);
        let response = HttpResponse::builder().body(jpeg.clone()).unwrap();
        mock.replies.borrow_mut().push_back(Ok(response.into()));
        assert_eq!(mock.run(&config).await.unwrap(), jpeg);
        assert_eq!(mock.dns.borrow().len(), 1);
        assert!(mock.requests.borrow().is_empty());
        {
            let calls = mock.proxied_requests.borrow();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].0, ORIGIN);
            assert_eq!(calls[0].2, Some(vec![public_addr]));
        }

        let mock = Mock::default();
        mock.redirect(302, "/next");
        let mixed = vec![public_addr, "10.0.0.1:443".parse().unwrap()];
        mock.answers.borrow_mut().push_back(vec![public_addr]);
        mock.answers.borrow_mut().push_back(mixed);
        assert_eq!(mock.run(&config).await, Err(Permission));
        assert_eq!(mock.dns.borrow().len(), 2);
        assert_eq!(mock.proxied_requests.borrow().len(), 1);
    }

    let remote_dns_cfg = Config {
        proxy: ProxyConfig::Custom("socks5h://127.0.0.1:1080".into()),
        ..Default::default()
    };
    let mock = Mock::default();
    let private = vec!["127.0.0.1:443".parse().unwrap()];
    mock.answers.borrow_mut().push_back(private);
    let response = HttpResponse::builder().body(jpeg.clone()).unwrap();
    mock.replies.borrow_mut().push_back(Ok(response.into()));
    assert_eq!(mock.run(&remote_dns_cfg).await.unwrap(), jpeg);
    assert!(mock.dns.borrow().is_empty());
    assert!(mock.requests.borrow().is_empty());
    let calls = mock.proxied_requests.borrow();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].2.is_none());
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
