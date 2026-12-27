//! Keeps other websites from driving the device through a visitor's browser.
//!
//! Without a password every request is authorised, so a page on any site could
//! otherwise post JSON-RPC to the device or open its signaling WebSocket.
//! Clients that are not browsers send neither `Origin` nor `Sec-Fetch-Site`
//! and are not affected.

use std::net::IpAddr;

use salvo::http::header::{HeaderName, ORIGIN, UPGRADE};
use salvo::http::uri::{Authority, Uri};
use salvo::http::{HeaderMap, Method};
use salvo::prelude::*;
use serde_json::json;
use tracing::warn;

use crate::config::api_token::bearer_token;
use crate::config::{Config, get_config_manager};

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");
const X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");

/// Suffixes that public DNS never delegates to an outsider, so a name under
/// one cannot be rebound to the device's address.
const LOCAL_SUFFIXES: &[&str] =
    &["local", "localhost", "lan", "home", "internal", "localdomain", "home.arpa", "ts.net"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    /// The request was started by a page of another site.
    CrossOrigin,
    /// The host name could belong to a public site that points at the device.
    UntrustedHost,
}

impl Rejection {
    fn message(self) -> &'static str {
        match self {
            Self::CrossOrigin => "Cross-origin request refused",
            Self::UntrustedHost => {
                "Unknown host name refused while no password is set: open the device by IP \
                 address or .local name, or set a password"
            }
        }
    }
}

/// Which host names requests may use, taken from the configuration.
#[derive(Debug, Clone, Default)]
pub struct HostPolicy {
    /// A password protects the device. A rebound name then gains nothing: the
    /// browser does not send it the session cookie.
    password_set: bool,
    hostname: Option<String>,
    domain: Option<String>,
}

impl HostPolicy {
    pub fn from_config(config: &Config) -> Self {
        Self {
            password_set: config.local_auth_mode == "password",
            hostname: config.network_config.hostname.clone(),
            domain: config.network_config.domain.clone(),
        }
    }

    fn trusts(&self, authority: &Authority) -> bool {
        if self.password_set {
            return true;
        }
        let host = authority.host().trim_end_matches('.').to_ascii_lowercase();
        let literal = host.trim_start_matches('[').trim_end_matches(']');
        if literal.parse::<IpAddr>().is_ok() || !host.contains('.') {
            return true;
        }
        LOCAL_SUFFIXES.iter().any(|suffix| is_under(&host, suffix))
            || self.hostname.as_deref().is_some_and(|name| host.eq_ignore_ascii_case(name))
            || self.domain.as_deref().is_some_and(|domain| is_under(&host, domain))
    }
}

fn is_under(host: &str, suffix: &str) -> bool {
    let suffix = suffix.trim_matches('.').to_ascii_lowercase();
    !suffix.is_empty()
        && host
            .strip_suffix(suffix.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

fn header<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Decides whether a request may reach the routes.
pub fn check(
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    policy: &HostPolicy,
) -> Result<(), Rejection> {
    // HTTP/2 carries the host in the URI, HTTP/1.1 in the header.
    let host = uri
        .authority()
        .cloned()
        .or_else(|| header(headers, &salvo::http::header::HOST).and_then(|host| host.parse().ok()));
    if host.as_ref().is_some_and(|host| !policy.trusts(host)) {
        return Err(Rejection::UntrustedHost);
    }

    // Plain reads change nothing and their answer is unreadable to other sites.
    let is_read = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if is_read && !headers.contains_key(UPGRADE) {
        return Ok(());
    }

    // Set by the browser and out of reach of page scripts. Only sent to
    // HTTPS and localhost, hence the Origin comparison below.
    if let Some(site) = header(headers, &SEC_FETCH_SITE) {
        return match site {
            "same-origin" | "none" => Ok(()),
            _ => Err(Rejection::CrossOrigin),
        };
    }

    let Some(origin) = headers.get(ORIGIN) else {
        return Ok(());
    };
    let origin = origin
        .to_str()
        .ok()
        .and_then(|origin| origin.split_once("://"))
        .and_then(|(_, authority)| authority.parse::<Authority>().ok())
        .ok_or(Rejection::CrossOrigin)?;
    // A reverse proxy may replace Host; a page cannot set X-Forwarded-Host
    // on another site without a preflight, which the device never grants.
    let forwarded = header(headers, &X_FORWARDED_HOST)
        .and_then(|hosts| hosts.split(',').next())
        .and_then(|host| host.trim().parse::<Authority>().ok());
    if host.as_ref() == Some(&origin) || forwarded.as_ref() == Some(&origin) {
        Ok(())
    } else {
        Err(Rejection::CrossOrigin)
    }
}

#[handler]
pub(super) async fn origin_guard_hoop(req: &mut Request, res: &mut Response, ctrl: &mut FlowCtrl) {
    let config_manager = get_config_manager();
    let policy = config_manager.read(HostPolicy::from_config).await;
    let Err(rejection) = check(req.method(), req.uri(), req.headers(), &policy) else {
        return;
    };

    // Other sites do not know the API token, so its holder may come from anywhere.
    if let Some(token) =
        header(req.headers(), &salvo::http::header::AUTHORIZATION).and_then(bearer_token)
        && config_manager.validate_api_token(token).await
    {
        return;
    }

    warn!(
        ?rejection,
        origin = ?req.headers().get(ORIGIN),
        host = ?req.headers().get(salvo::http::header::HOST),
        path = req.uri().path(),
        "request refused"
    );
    res.status_code(StatusCode::FORBIDDEN);
    res.render(Json(json!({"error": rejection.message()})));
    ctrl.skip_rest();
}
