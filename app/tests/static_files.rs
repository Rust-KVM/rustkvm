use rustkvm::web::static_files::{cache_control, router};
use salvo::conn::Acceptor;
use salvo::prelude::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const IMMUTABLE: &str = "public, max-age=31536000, immutable";

#[test]
fn files_with_a_content_hash_are_kept() {
    for path in [
        "/base-9407f9e5c0769d74.css",
        "/rkvm-web-c10196113f3022.js",
        "/rkvm-web-c10196113f3022_bg.wasm",
    ] {
        assert_eq!(cache_control(path), IMMUTABLE, "{path}");
    }
}

#[test]
fn files_without_a_content_hash_are_checked_every_time() {
    for path in ["/", "/index.html", "/favicon.ico", "/rkvm-web.js", "/well-made.css"] {
        assert_eq!(cache_control(path), "no-cache", "{path}");
    }
}

/// Serves the real router on a free port and returns the reply head (status
/// line and headers) to `GET path` with `extra` header lines, in lower case.
async fn get(path: &str, extra: &str) -> anyhow::Result<String> {
    let acceptor = TcpListener::new("127.0.0.1:0").bind().await;
    let addr = acceptor.holdings()[0].local_addr.clone().into_std();
    let addr = addr.ok_or_else(|| anyhow::anyhow!("no TCP address"))?;
    let server = tokio::spawn(Server::new(acceptor).serve(router()));

    let mut stream = TcpStream::connect(addr).await?;
    let request =
        format!("GET {path} HTTP/1.1\r\nHost: device\r\nConnection: close\r\n{extra}\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await?;
    server.abort();
    let reply = String::from_utf8_lossy(&reply).into_owned();
    Ok(reply.split("\r\n\r\n").next().unwrap_or_default().to_ascii_lowercase())
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(": "))
}

#[tokio::test]
async fn the_page_is_revalidated_with_its_etag() -> anyhow::Result<()> {
    let page = get("/", "").await?;
    assert!(page.starts_with("http/1.1 200"), "{page}");
    assert_eq!(header(&page, "cache-control"), Some("no-cache"), "{page}");

    let etag = header(&page, "etag").expect("index.html has an ETag");
    let again = get("/", &format!("If-None-Match: {etag}\r\n")).await?;
    assert!(again.starts_with("http/1.1 304"), "{again}");
    Ok(())
}

#[tokio::test]
async fn a_missing_file_is_not_cached() -> anyhow::Result<()> {
    let reply = get("/rkvm-web-0123456789abcdef.js", "").await?;
    assert!(reply.starts_with("http/1.1 404"), "{reply}");
    assert_eq!(header(&reply, "cache-control"), None, "{reply}");
    Ok(())
}
