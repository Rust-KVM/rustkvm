use rustkvm::config::Config;
use rustkvm::web::origin_guard::{HostPolicy, Rejection, check};
use salvo::http::uri::Uri;
use salvo::http::{HeaderMap, HeaderName, HeaderValue, Method};

fn policy(mode: &str) -> HostPolicy {
    let mut config = Config { local_auth_mode: mode.to_string(), ..Config::default() };
    config.network_config.hostname = Some("kvm.example.org".to_string());
    config.network_config.domain = Some("corp.example.net".to_string());
    HostPolicy::from_config(&config)
}

fn run(
    mode: &str,
    method: Method,
    uri: &'static str,
    headers: &[(&'static str, &'static str)],
) -> Result<(), Rejection> {
    let map: HeaderMap = headers
        .iter()
        .map(|(k, v)| (HeaderName::from_static(k), HeaderValue::from_static(v)))
        .collect();
    check(&method, &Uri::from_static(uri), &map, &policy(mode))
}

const REFUSED: Result<(), Rejection> = Err(Rejection::CrossOrigin);

#[test]
fn clients_without_browser_headers_pass() {
    for mode in ["noPassword", "password", ""] {
        assert_eq!(run(mode, Method::POST, "/mcp", &[("host", "192.168.1.6")]), Ok(()));
        assert_eq!(run(mode, Method::POST, "/device/rpc", &[("host", "rustkvm.local")]), Ok(()));
        let upgrade = [("host", "192.168.1.6"), ("upgrade", "websocket")];
        assert_eq!(run(mode, Method::GET, "/webrtc/signaling/client", &upgrade), Ok(()));
    }
}

#[test]
fn own_page_passes() {
    for (host, origin) in [
        ("192.168.1.6", "http://192.168.1.6"),
        ("rustkvm.local", "https://rustkvm.local"),
        ("[fd00::6]:8443", "https://[fd00::6]:8443"),
        ("RustKVM.local", "http://rustkvm.local"),
    ] {
        let headers = [("host", host), ("origin", origin)];
        assert_eq!(run("noPassword", Method::POST, "/device/rpc", &headers), Ok(()), "{origin}");
    }
    // HTTP/2 has no Host header.
    let h2 = [("origin", "https://192.168.1.6")];
    assert_eq!(run("noPassword", Method::POST, "https://192.168.1.6/mcp", &h2), Ok(()));
}

#[test]
fn other_sites_cannot_change_state() {
    for origin in ["https://evil.example", "http://192.168.1.6:8080", "null", "http://192.168.1.60"]
    {
        let headers = [("host", "192.168.1.6"), ("origin", origin)];
        for method in [Method::POST, Method::PUT, Method::DELETE] {
            assert_eq!(run("noPassword", method, "/device/rpc", &headers), REFUSED, "{origin}");
        }
        // First-run setup is reachable without any login.
        assert_eq!(run("", Method::POST, "/device/setup", &headers), REFUSED, "{origin}");
    }
    let no_host = [("origin", "https://evil.example")];
    assert_eq!(run("noPassword", Method::POST, "/mcp", &no_host), REFUSED);
}

#[test]
fn other_sites_cannot_open_the_signaling_socket() {
    let headers =
        [("host", "192.168.1.6"), ("upgrade", "websocket"), ("origin", "https://evil.example")];
    assert_eq!(run("noPassword", Method::GET, "/webrtc/signaling/client", &headers), REFUSED);
    // WebSocket over HTTP/2 is a CONNECT request.
    let h2 = [("origin", "https://evil.example")];
    let uri = "https://192.168.1.6/webrtc/signaling/client";
    assert_eq!(run("noPassword", Method::CONNECT, uri, &h2), REFUSED);
}

#[test]
fn links_from_other_sites_still_open_the_page() {
    let headers = [("host", "192.168.1.6"), ("sec-fetch-site", "cross-site")];
    assert_eq!(run("noPassword", Method::GET, "/", &headers), Ok(()));
}

#[test]
fn fetch_metadata_decides_when_present() {
    let post = |site| {
        let headers =
            [("host", "127.0.0.1:80"), ("origin", "https://kvm.test"), ("sec-fetch-site", site)];
        run("password", Method::POST, "/device/rpc", &headers)
    };
    assert_eq!(post("same-origin"), Ok(()));
    assert_eq!(post("cross-site"), REFUSED);
    assert_eq!(post("same-site"), REFUSED);
}

#[test]
fn proxy_that_replaces_host_passes_with_forwarded_host() {
    let headers =
        [("host", "192.168.1.6"), ("origin", "http://kvm.test"), ("x-forwarded-host", "kvm.test")];
    assert_eq!(run("password", Method::POST, "/device/rpc", &headers), Ok(()));
}

#[test]
fn rebound_names_are_refused_without_a_password() {
    // DNS rebinding: Origin and Host agree, but both are the attacker's name.
    let headers = [("host", "evil.example"), ("origin", "http://evil.example")];
    for mode in ["noPassword", ""] {
        assert_eq!(run(mode, Method::POST, "/device/rpc", &headers), Err(Rejection::UntrustedHost));
        assert_eq!(
            run(mode, Method::GET, "/device/screenshot", &headers),
            Err(Rejection::UntrustedHost)
        );
    }
    assert_eq!(run("password", Method::POST, "/device/rpc", &headers), Ok(()));
}

#[test]
fn local_and_configured_names_are_trusted_without_a_password() {
    for host in [
        "10.0.0.5:80",
        "[::1]",
        "localhost:8000",
        "rustkvm",
        "rustkvm.local.",
        "kvm.home.arpa",
        "kvm.tail1234.ts.net",
        "kvm.example.org",
        "lab.corp.example.net",
    ] {
        assert_eq!(run("noPassword", Method::GET, "/", &[("host", host)]), Ok(()), "{host}");
    }
    for host in ["evillocal.example", "xts.net", "example.org", "evil-corp.example.net"] {
        assert_eq!(
            run("noPassword", Method::GET, "/", &[("host", host)]),
            Err(Rejection::UntrustedHost),
            "{host}"
        );
    }
}
