use salvo::http::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue};
use salvo::prelude::*;

use super::global_app_state;
use super::types::{
    ApiResponse, CloudStateResponse, DeviceStatusResponse, LocalDeviceResponse, SetupRequest,
};
use crate::cloud::types::CloudRegisterRequest;
use crate::config::get_config_manager;

#[endpoint]
pub(super) async fn handle_device() -> Result<Json<LocalDeviceResponse>, StatusError> {
    let config_manager = get_config_manager();
    let config = config_manager.get().await;

    Ok(Json(LocalDeviceResponse {
        auth_mode: Some(config.local_auth_mode),
        device_id: config.device_id,
        loopback_only: config.local_loopback_only,
    }))
}

#[endpoint]
pub(super) async fn handle_device_status() -> Result<Json<DeviceStatusResponse>, StatusError> {
    let config_manager = get_config_manager();
    let is_setup = config_manager.is_setup().await;

    Ok(Json(DeviceStatusResponse { is_setup }))
}

/// First-run setup. Everything is checked before anything is saved: a device
/// in password mode without a password can no longer be set up or logged in to.
#[endpoint]
pub(super) async fn handle_device_setup(
    req: &mut Request,
    res: &mut Response,
) -> Result<Json<ApiResponse>, StatusError> {
    let config_manager = get_config_manager();
    let already_set_up = || StatusError::bad_request().brief("Device is already set up");
    if config_manager.is_setup().await {
        return Err(already_set_up());
    }

    let setup_req: SetupRequest = req
        .parse_json()
        .await
        .map_err(|e| StatusError::bad_request().brief(format!("Invalid JSON: {e}")))?;

    let hashed_password = match setup_req.local_auth_mode.as_str() {
        "password" => {
            let password = setup_req.password.unwrap_or_default();
            Some(super::auth::hash_new_password(&password).await?)
        }
        "noPassword" => None,
        _ => return Err(StatusError::bad_request().brief("Invalid localAuthMode")),
    };
    let with_password = hashed_password.is_some();

    if !config_manager
        .switch_auth_mode("", &setup_req.local_auth_mode, hashed_password)
        .await
        .map_err(|_| StatusError::internal_server_error().brief("Failed to save config"))?
    {
        return Err(already_set_up());
    }
    if with_password {
        super::auth::restart_logins(res).await?;
    }

    Ok(Json(ApiResponse { message: "Device setup completed successfully".to_string() }))
}

#[endpoint]
pub(super) async fn handle_cloud_register(
    req: &mut Request,
) -> Result<Json<ApiResponse>, StatusError> {
    global_app_state().ok_or_else(StatusError::internal_server_error)?;
    let cloud_manager = crate::cloud::manager::get_cloud_manager();

    let register_req: CloudRegisterRequest = match req.parse_json().await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("Invalid register JSON: {}", e);
            return Err(StatusError::bad_request().brief("Invalid request body"));
        }
    };

    match cloud_manager.register_device(register_req).await {
        Ok(_) => Ok(Json(ApiResponse { message: "Cloud registration successful".to_string() })),
        Err(e) => {
            tracing::error!("Cloud registration failed: {}", e);
            Err(StatusError::bad_request().brief(format!("Cloud registration failed: {}", e)))
        }
    }
}

#[endpoint]
pub(super) async fn handle_cloud_status() -> Result<Json<CloudStateResponse>, StatusError> {
    global_app_state().ok_or_else(StatusError::internal_server_error)?;
    let cloud_state = crate::cloud::manager::get_cloud_manager().get_cloud_state().await;

    Ok(Json(CloudStateResponse {
        connected: cloud_state.connected,
        url: cloud_state.url,
        app_url: cloud_state.app_url,
    }))
}

#[endpoint]
pub(super) async fn handle_health(res: &mut Response) {
    res.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.render(Json(crate::observability::health::health_report().await));
}

#[endpoint]
pub(super) async fn handle_screenshot(res: &mut Response) -> Result<(), StatusError> {
    let jpeg = crate::video::capture_screenshot_jpeg()
        .await
        .map_err(|e| StatusError::service_unavailable().brief(format!("screenshot: {e:#}")))?;
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("image/jpeg"));
    res.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.write_body(jpeg)
        .map_err(|e| StatusError::internal_server_error().brief(format!("write body: {e}")))?;
    Ok(())
}

#[endpoint]
pub(super) async fn handle_mcp(req: &mut Request, res: &mut Response) -> Result<(), StatusError> {
    let body = req
        .payload()
        .await
        .map_err(|e| StatusError::bad_request().brief(format!("read body: {e}")))?;
    match crate::mcp::McpServer::new(crate::api::default_registry()).handle(body).await {
        Some(response) => res.render(Json(response)),
        None => {
            res.status_code(StatusCode::ACCEPTED);
        }
    }
    Ok(())
}

#[endpoint]
pub(super) async fn handle_rpc(req: &mut Request, res: &mut Response) -> Result<(), StatusError> {
    let body = req
        .payload()
        .await
        .map_err(|e| StatusError::bad_request().brief(format!("read body: {e}")))?;
    let response =
        crate::api::JsonRpcProcessor::new(crate::api::default_registry()).dispatch(body).await;
    res.render(Json(response));
    Ok(())
}

#[endpoint]
pub(super) async fn handle_robots_txt(res: &mut Response) {
    res.headers_mut().insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    res.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
    res.write_body("User-agent: *\nDisallow: /").ok();
}
