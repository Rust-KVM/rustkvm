use salvo::prelude::*;
use serde_json::json;
use tracing::{debug, warn};

use crate::config::api_token::bearer_token;
use crate::config::get_config_manager;

#[handler]
pub async fn auth_middleware(
    req: &mut Request,
    _depot: &mut Depot,
    res: &mut Response,
    ctrl: &mut FlowCtrl,
) {
    let config_manager = get_config_manager();

    // Also true in noPassword mode, whatever the cookie.
    let cookie = req.cookie("authToken").map(|cookie| cookie.value()).unwrap_or_default();
    if config_manager.validate_auth_token(cookie).await {
        debug!("Authentication successful: valid auth token or noPassword mode");
        return;
    }

    if let Some(auth_header) = req.headers().get("Authorization")
        && let Ok(auth_str) = auth_header.to_str()
        && let Some(token) = bearer_token(auth_str)
        && config_manager.validate_api_token(token).await
    {
        debug!("Authentication successful: valid API bearer token");
        return;
    }

    warn!("Authentication failed: invalid or missing auth token");
    res.status_code(StatusCode::UNAUTHORIZED);
    res.render(Json(json!({"error": "Unauthorized"})));
    ctrl.skip_rest();
}

#[handler]
pub async fn public_middleware(
    req: &mut Request,
    _depot: &mut Depot,
    _res: &mut Response,
    _ctrl: &mut FlowCtrl,
) {
    debug!("Public route accessed: {}", req.uri().path());
}
