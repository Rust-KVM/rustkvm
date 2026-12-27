//! The web UI's files: embedded in the binary, or read from
//! `RUSTKVM_SERVE_DIR` when that is set at build time.

use salvo::http::header::{CACHE_CONTROL, HeaderValue};
use salvo::prelude::*;
use salvo::serve_static::{StaticDir, static_embed};

use crate::assets::ClientAssets;

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const REVALIDATE: &str = "no-cache";

pub fn router() -> Router {
    // gzip only: `Compression::new()` also enables zstd, which salvo 0.93 links
    // through a zstd crate with open advisories (see deny.toml).
    let compression = Compression::new().disable_all().enable_gzip(CompressionLevel::Fastest);
    let router = Router::with_path("{*path}").hoop(compression).hoop(cache_control_hoop);

    // Only "/" maps to the app; the frontend has no client-side routes, so
    // unknown paths (and /favicon.ico) get a 404 rather than index.html served
    // as every file.
    match option_env!("RUSTKVM_SERVE_DIR") {
        Some(dir) => router.get(StaticDir::new(dir).defaults("index.html")),
        None => router.get(static_embed::<ClientAssets>().defaults("index.html")),
    }
}

/// `Cache-Control` for a file of the web UI. Trunk puts a content hash in the
/// name of every file but `index.html` (the script and the WASM share the hash
/// of the compiled WASM), so those can be kept for good: a new build has new
/// names. `index.html` points at them and is checked every time, which is what
/// makes a browser pick up new firmware.
pub fn cache_control(path: &str) -> &'static str {
    if has_content_hash(path) { IMMUTABLE } else { REVALIDATE }
}

/// Whether the file name ends in `-<hash>`, as in `base-9407f9e5c0769d74.css`
/// or `rkvm-web-c10196113f3022_bg.wasm`. Trunk drops leading zeros, so the
/// hash can be shorter than 16 digits.
fn has_content_hash(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.split('.').next().unwrap_or(name);
    let stem = stem.strip_suffix("_bg").unwrap_or(stem);
    stem.rsplit_once('-').is_some_and(|(_, hash)| {
        (10..=16).contains(&hash.len()) && hash.bytes().all(|b| b.is_ascii_hexdigit())
    })
}

#[handler]
async fn cache_control_hoop(
    req: &mut Request,
    depot: &mut Depot,
    res: &mut Response,
    ctrl: &mut FlowCtrl,
) {
    ctrl.call_next(req, depot, res).await;
    // A 404 must not stick: after an update the file may exist.
    let found = matches!(
        res.status_code,
        Some(StatusCode::OK | StatusCode::PARTIAL_CONTENT | StatusCode::NOT_MODIFIED)
    );
    if found {
        let value = HeaderValue::from_static(cache_control(req.uri().path()));
        res.headers_mut().insert(CACHE_CONTROL, value);
    }
}
