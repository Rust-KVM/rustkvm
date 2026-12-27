use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use salvo::prelude::*;
use tokio::task::JoinHandle;
use tracing::info;

use crate::cli::NetworkArgs;
use crate::config::get_config_manager;
use crate::state::AppState;
use crate::tls;

mod auth;
mod device;
mod pprof;
mod ratelimit;
mod routes;
mod storage;
mod types;
mod webrtc_handlers;

static GLOBAL_APP_STATE: OnceLock<Arc<AppState>> = OnceLock::new();

pub fn get_global_app_state() -> &'static Arc<AppState> {
    GLOBAL_APP_STATE.get().expect("Global app state not initialized")
}

pub(crate) fn global_app_state() -> Option<Arc<AppState>> {
    GLOBAL_APP_STATE.get().cloned()
}

pub async fn init(hostname: &str, network: &NetworkArgs) -> Result<JoinHandle<()>> {
    let app_state = Arc::new(AppState::new());

    GLOBAL_APP_STATE
        .set(app_state.clone())
        .map_err(|_| anyhow::anyhow!("Failed to initialize global AppState"))?;

    let app = Router::new()
        .hoop(routes::security_headers_hoop)
        .push(Router::with_path("/robots.txt").get(device::handle_robots_txt))
        .push(routes::init_protected_routes().await?)
        .push(routes::init_public_routes().await?)
        .push(routes::init_developer_routes().await?)
        .push(routes::init_static_routes().await?);

    let doc = OpenApi::new("rustkvm api", "0.0.1").merge_router(&app);

    let app = app
        .unshift(doc.into_router("/api-doc/openapi.json"))
        .unshift(Scalar::new("/api-doc/openapi.json").into_router("/scalar-ui"));

    let rustls_config = tls::serve(hostname).await?;

    let loopback_only = get_config_manager().read(|cfg| cfg.local_loopback_only).await;
    let bind_address = |mut addr: SocketAddr| {
        if loopback_only {
            addr.set_ip(Ipv4Addr::LOCALHOST.into());
        }
        addr
    };
    let http = bind_address(network.http_addr);
    let https = bind_address(network.https_addr);
    info!("Starting web server - HTTP: {http}, HTTPS: {https}, loopback_only: {loopback_only}");

    let acceptor =
        TcpListener::new(https).rustls(rustls_config).join(TcpListener::new(http)).bind().await;

    let handle = tokio::spawn(async move {
        Server::new(acceptor).serve(app).await;
    });

    Ok(handle)
}
