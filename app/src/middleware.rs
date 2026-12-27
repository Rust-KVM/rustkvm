use base64::Engine as _;
use base64::engine::general_purpose;
use salvo::http::HeaderValue;
use salvo::prelude::*;
use serde_json::json;
use tracing::{debug, warn};

use crate::config::api_token::{bearer_token, hash_token};
use crate::config::{get_config_manager, get_dev_mode_state};
use crate::web::auth::check_password;
use crate::web::sessions::{LOGIN_SESSIONS, Login};

fn extract_basic_auth(auth_header: &str) -> Option<(String, String)> {
    if !auth_header.starts_with("Basic ") {
        return None;
    }

    let encoded = &auth_header[6..];
    if let Ok(decoded_bytes) = general_purpose::STANDARD.decode(encoded)
        && let Ok(decoded_str) = String::from_utf8(decoded_bytes)
        && let Some((username, password)) = decoded_str.split_once(':')
    {
        return Some((username.to_string(), password.to_string()));
    }
    None
}

async fn authenticate(req: &Request) -> Option<Login> {
    let config_manager = get_config_manager();

    if config_manager.read(|c| c.local_auth_mode == "noPassword").await {
        return Some(Login::NoPassword);
    }

    if let Some(cookie) = req.cookie("authToken")
        && let Some(id) = LOGIN_SESSIONS.find(cookie.value(), chrono::Utc::now().timestamp()).await
    {
        return Some(Login::Browser(id.into()));
    }

    let header = req.headers().get("Authorization")?.to_str().ok()?;
    let token = bearer_token(header)?;
    config_manager
        .validate_api_token(token)
        .await
        .then(|| Login::ApiToken(hash_token(token).into()))
}

/// Lets a request through with its [`Login`] in the depot.
#[handler]
pub async fn auth_middleware(
    req: &mut Request,
    depot: &mut Depot,
    res: &mut Response,
    ctrl: &mut FlowCtrl,
) {
    if let Some(login) = authenticate(req).await {
        depot.insert_typed(login);
        return;
    }

    warn!("Authentication failed: invalid or missing auth token");
    res.status_code(StatusCode::UNAUTHORIZED);
    res.render(Json(json!({"error": "Unauthorized"})));
    ctrl.skip_rest();
}

#[handler]
pub async fn developer_auth_middleware(
    req: &mut Request,
    _depot: &mut Depot,
    res: &mut Response,
    ctrl: &mut FlowCtrl,
) {
    match get_dev_mode_state().await {
        Ok(dev_state) => {
            if !dev_state.enabled {
                warn!("Developer mode access denied: developer mode not enabled");
                res.status_code(StatusCode::UNAUTHORIZED);
                res.render(Json(json!({"error": "Developer mode is not enabled"})));
                ctrl.skip_rest();
                return;
            }
        }
        Err(e) => {
            warn!("Failed to check developer mode state: {}", e);
            res.status_code(StatusCode::INTERNAL_SERVER_ERROR);
            res.render(Json(json!({"error": "Failed to get developer mode state"})));
            ctrl.skip_rest();
            return;
        }
    }

    if get_config_manager().read(|c| c.local_auth_mode == "noPassword").await {
        warn!("Developer mode access denied: noPassword mode");
        res.status_code(StatusCode::FORBIDDEN);
        res.render(Json(json!({"error": "The resource is not available in noPassword mode"})));
        ctrl.skip_rest();
        return;
    }

    if let Some(auth_header) = req.headers().get("Authorization")
        && let Ok(auth_str) = auth_header.to_str()
        && let Some((_, password)) = extract_basic_auth(auth_str)
    {
        match check_password(req, res, &password).await {
            Ok(()) => return,
            Err(e) if e.code == StatusCode::TOO_MANY_REQUESTS => {
                res.render(e);
                ctrl.skip_rest();
                return;
            }
            Err(_) => {}
        }
    }

    warn!("Developer authentication failed: invalid or missing Basic Auth");
    res.headers_mut()
        .insert("WWW-Authenticate", HeaderValue::from_static("Basic realm=\"RustKVM\""));
    res.status_code(StatusCode::UNAUTHORIZED);
    res.render(Json(json!({"error": "Basic auth is required"})));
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
