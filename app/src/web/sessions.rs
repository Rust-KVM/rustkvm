use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use once_cell::sync::Lazy;
use tokio::sync::Mutex;
use tracing::warn;
use uuid::Uuid;

use crate::config::api_token::hash_token;
use crate::config::get_config_manager;
use crate::config::persistence::write_atomic_secret;

pub const SESSION_DAYS: i64 = 7;
const SESSION_SECS: i64 = SESSION_DAYS * 24 * 60 * 60;
/// A script that logs in for every call must not grow the file forever.
const MAX_SESSIONS: usize = 32;
const SESSIONS_PATH: &str = "/userdata/rustkvm/sessions.json";

pub static LOGIN_SESSIONS: Lazy<LoginSessions> = Lazy::new(|| LoginSessions::load(SESSIONS_PATH));

/// Browser logins: SHA-256 of the cookie token → expiry (Unix seconds). Saved
/// outside `config.toml` so an older build, which rejects unknown config
/// keys, still starts after a downgrade.
#[derive(Debug)]
pub struct LoginSessions {
    path: PathBuf,
    sessions: Mutex<HashMap<String, i64>>,
}

impl LoginSessions {
    /// An unreadable file only means that people have to log in again.
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let sessions = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                warn!("ignoring damaged login sessions in {}: {e}", path.display());
                HashMap::new()
            }),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!("cannot read login sessions from {}: {e}", path.display());
                }
                HashMap::new()
            }
        };
        Self { path, sessions: Mutex::new(sessions) }
    }

    /// Starts a login and returns the token for the cookie. A login that
    /// cannot be saved still works until the app restarts: a full or read-only
    /// data partition must not lock people out.
    pub async fn create(&self, now: i64) -> String {
        let token = Uuid::new_v4().to_string();
        let id = hash_token(&token);
        let saved = self.change(|sessions| {
            sessions.retain(|_, expires| *expires > now);
            while sessions.len() >= MAX_SESSIONS {
                let Some(oldest) =
                    sessions.iter().min_by_key(|(_, expires)| **expires).map(|(id, _)| id.clone())
                else {
                    break;
                };
                sessions.remove(&oldest);
            }
            sessions.insert(id, now + SESSION_SECS);
        });
        if let Err(e) = saved.await {
            warn!("this login ends when the app restarts: {e:#}");
        }
        token
    }

    /// The id of the live login that `token` belongs to.
    pub async fn find(&self, token: &str, now: i64) -> Option<String> {
        let id = hash_token(token);
        self.is_live(&id, now).await.then_some(id)
    }

    pub async fn is_live(&self, id: &str, now: i64) -> bool {
        self.sessions.lock().await.get(id).is_some_and(|expires| *expires > now)
    }

    pub async fn remove(&self, id: &str) -> Result<()> {
        self.change(|sessions| {
            sessions.remove(id);
        })
        .await
    }

    pub async fn clear(&self) -> Result<()> {
        self.change(HashMap::clear).await
    }

    /// Changes the logins in memory in any case. When the file cannot be
    /// written it is removed, or logins that ended would be back after a restart.
    async fn change(&self, f: impl FnOnce(&mut HashMap<String, i64>)) -> Result<()> {
        let mut sessions = self.sessions.lock().await;
        f(&mut sessions);
        let Err(e) = write_atomic_secret(&self.path, &serde_json::to_vec(&*sessions)?).await else {
            return Ok(());
        };
        warn!("logins are kept in memory only: {e:#}");
        match tokio::fs::remove_file(&self.path).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

/// How a request, or the WebRTC session it opened, was let in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Login {
    /// The device has no password.
    NoPassword,
    /// Browser login, by the hash of its cookie token.
    Browser(Arc<str>),
    /// Script or agent, by the hash of its API token.
    ApiToken(Arc<str>),
    /// Through the cloud relay (`cloud::websocket` checks the user).
    Cloud,
}

impl Login {
    /// False once the login was ended: logout, a new password, a revoked token.
    pub async fn is_valid(&self) -> bool {
        match self {
            Self::NoPassword => {
                get_config_manager().read(|c| c.local_auth_mode == "noPassword").await
            }
            Self::Browser(id) => LOGIN_SESSIONS.is_live(id, chrono::Utc::now().timestamp()).await,
            Self::ApiToken(hash) => {
                get_config_manager()
                    .read(|c| c.api_token_sha256.as_deref() == Some(hash.as_ref()))
                    .await
            }
            Self::Cloud => true,
        }
    }
}
