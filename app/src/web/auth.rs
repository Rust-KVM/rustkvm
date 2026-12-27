use std::time::Instant;

use rkvm_proto::auth::{PasswordProblem, password_problem};
use salvo::http::cookie::{Cookie, SameSite};
use salvo::prelude::*;

use super::close_ended_sessions;
use super::ratelimit::{PASSWORD_RATE_LIMITER, client_ip};
use super::sessions::{LOGIN_SESSIONS, Login, SESSION_DAYS};
use super::types::{ApiResponse, ChangePasswordRequest, LoginRequest, SetPasswordRequest};
use crate::config::get_config_manager;

fn set_auth_cookie(res: &mut Response, token: &str, max_age: time::Duration) {
    let cookie = Cookie::build(("authToken", token.to_string()))
        .max_age(max_age)
        .path("/")
        .http_only(true)
        .secure(false)
        .same_site(SameSite::Lax)
        .build();
    if let Ok(value) = salvo::http::HeaderValue::from_str(&cookie.to_string()) {
        res.headers_mut().append("Set-Cookie", value);
    }
}

fn save_failed(e: anyhow::Error) -> StatusError {
    tracing::error!("saving login settings failed: {e:#}");
    StatusError::internal_server_error().brief("Failed to save configuration")
}

/// Checks the device password. Every request that carries one comes through
/// here, so each guess counts towards the lockout whatever the endpoint.
pub(crate) async fn check_password(
    req: &Request,
    res: &mut Response,
    password: &str,
) -> Result<(), StatusError> {
    let ip = client_ip(req);
    if let Err(retry_after) = PASSWORD_RATE_LIMITER.begin_attempt(ip, Instant::now()) {
        res.headers_mut().insert("Retry-After", retry_after.into());
        return Err(StatusError::too_many_requests()
            .brief("Too many failed attempts. Please try again later."));
    }
    if !get_config_manager().validate_password(password).await {
        tracing::warn!("wrong device password from {ip}");
        return Err(StatusError::unauthorized().brief("Invalid password"));
    }
    PASSWORD_RATE_LIMITER.record_success(ip);
    Ok(())
}

pub(super) async fn hash_new_password(password: &str) -> Result<String, StatusError> {
    match password_problem(password) {
        Some(PasswordProblem::TooShort) => {
            return Err(StatusError::bad_request().brief("Password is too short"));
        }
        Some(PasswordProblem::TooLong) => {
            return Err(StatusError::bad_request().brief("Password is too long"));
        }
        None => {}
    }
    get_config_manager()
        .hash_password(password)
        .await
        .map_err(|_| StatusError::internal_server_error().brief("Failed to hash password"))
}

/// `ConfigManager::switch_auth_mode`, and ends every login from before the
/// switch. In a task of its own: closing the page right after changing the
/// password must not leave the old logins alive.
pub(super) async fn switch_auth_mode(
    from: &'static str,
    to: &'static str,
    hashed_password: Option<String>,
) -> Result<bool, StatusError> {
    let switch = tokio::spawn(async move {
        if !get_config_manager().switch_auth_mode(from, to, hashed_password).await? {
            return Ok(false);
        }
        let cleared = LOGIN_SESSIONS.clear().await;
        if to == "password" {
            // The live session of this browser ends too and comes back with
            // the new cookie, so give the page a second to say so.
            tokio::spawn(async {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                close_ended_sessions().await;
            });
        }
        cleared.map(|()| true)
    });
    switch.await.map_err(|e| save_failed(e.into()))?.map_err(save_failed)
}

pub(super) async fn start_login(res: &mut Response) {
    let token = LOGIN_SESSIONS.create(chrono::Utc::now().timestamp()).await;
    set_auth_cookie(res, &token, time::Duration::days(SESSION_DAYS));
}

#[endpoint]
pub(super) async fn handle_login_local(
    req: &mut Request,
    res: &mut Response,
) -> Result<Json<ApiResponse>, StatusError> {
    if get_config_manager().read(|c| c.local_auth_mode == "noPassword").await {
        return Err(StatusError::bad_request().brief("Login is disabled in noPassword mode"));
    }

    let login_req: LoginRequest = req
        .parse_json()
        .await
        .map_err(|e| StatusError::bad_request().brief(format!("Invalid JSON: {e}")))?;

    check_password(req, res, &login_req.password).await?;
    start_login(res).await;

    Ok(Json(ApiResponse { message: "Login successful".to_string() }))
}

/// Ends the login that sent the request; other browsers stay logged in.
#[endpoint]
pub(super) async fn handle_logout(
    depot: &mut Depot,
    res: &mut Response,
) -> Result<Json<ApiResponse>, StatusError> {
    if let Ok(Login::Browser(id)) = depot.get_typed::<Login>() {
        LOGIN_SESSIONS.remove(id).await.map_err(save_failed)?;
        close_ended_sessions().await;
    }
    set_auth_cookie(res, "", time::Duration::seconds(-1));

    Ok(Json(ApiResponse { message: "Logout successful".to_string() }))
}

#[endpoint]
pub(super) async fn create_password_local(
    req: &mut Request,
    res: &mut Response,
) -> Result<Json<ApiResponse>, StatusError> {
    let config_manager = get_config_manager();
    let not_open = || StatusError::bad_request().brief("Password mode is already enabled");
    if config_manager.read(|c| c.local_auth_mode != "noPassword").await {
        return Err(not_open());
    }

    let password_req: SetPasswordRequest = req
        .parse_json()
        .await
        .map_err(|e| StatusError::bad_request().brief(format!("Invalid JSON: {e}")))?;
    let hash = hash_new_password(&password_req.password).await?;

    if !switch_auth_mode("noPassword", "password", Some(hash)).await? {
        return Err(not_open());
    }
    start_login(res).await;

    Ok(Json(ApiResponse { message: "Password set successfully".to_string() }))
}

#[endpoint]
pub(super) async fn modify_password_local(
    req: &mut Request,
    res: &mut Response,
) -> Result<Json<ApiResponse>, StatusError> {
    let config_manager = get_config_manager();
    let not_enabled = || StatusError::bad_request().brief("Password mode is not enabled");
    if config_manager.read(|c| c.local_auth_mode != "password").await {
        return Err(not_enabled());
    }

    let change_req: ChangePasswordRequest = req
        .parse_json()
        .await
        .map_err(|e| StatusError::bad_request().brief(format!("Invalid JSON: {e}")))?;

    check_password(req, res, &change_req.old_password).await?;
    let hash = hash_new_password(&change_req.new_password).await?;

    if !switch_auth_mode("password", "password", Some(hash)).await? {
        return Err(not_enabled());
    }
    start_login(res).await;

    Ok(Json(ApiResponse { message: "Password updated successfully".to_string() }))
}

#[endpoint]
pub(super) async fn disable_local_password(
    req: &mut Request,
    res: &mut Response,
) -> Result<Json<ApiResponse>, StatusError> {
    let config_manager = get_config_manager();
    let not_enabled = || StatusError::bad_request().brief("Password mode is not enabled");
    if config_manager.read(|c| c.local_auth_mode != "password").await {
        return Err(not_enabled());
    }

    let login_req: LoginRequest = req
        .parse_json()
        .await
        .map_err(|e| StatusError::bad_request().brief(format!("Invalid JSON: {e}")))?;

    check_password(req, res, &login_req.password).await?;

    if !switch_auth_mode("password", "noPassword", None).await? {
        return Err(not_enabled());
    }
    set_auth_cookie(res, "", time::Duration::seconds(-1));

    Ok(Json(ApiResponse { message: "Password disabled successfully".to_string() }))
}
