use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, bail};
use tokio::sync::{RwLock, mpsc};
use tracing::{info, warn};

use crate::session::Session;
use crate::web::sessions::Login;

/// Live WebRTC sessions and the one that currently owns the device.
///
/// "Current" is the session whose offer was accepted last: it receives
/// device events and takes over from the one before it. There is exactly one
/// place that records it, here; connection counting for the video pipeline is
/// separate (`webrtc::get_active_session_count`).
#[derive(Debug)]
pub struct AppState {
    sessions: RwLock<HashMap<String, Session>>,
    current_session: RwLock<Option<Arc<str>>>,
    /// Outbound signaling for sessions negotiated over the local WebSocket,
    /// so device ICE candidates are pushed as soon as they are gathered.
    signaling: RwLock<HashMap<String, mpsc::UnboundedSender<String>>>,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            current_session: RwLock::new(None),
            signaling: RwLock::new(HashMap::new()),
        }
    }

    /// Stores a session. A session already stored under the same id (a second
    /// offer on one signaling connection) has its peer connection closed.
    ///
    /// Fails, closing the session, when its login ended in the meantime: a
    /// signaling socket opened before a logout or password change must not
    /// bring up a new session after it.
    pub async fn add_session(&self, session: Session) -> Result<()> {
        let (id, login) = (session.id.clone(), session.login.clone());
        let replaced = self.sessions.write().await.insert(session.id.to_string(), session);
        if let Some(pc) = replaced.and_then(|s| s.peer_connection) {
            tokio::spawn(async move {
                if let Err(e) = pc.close().await {
                    warn!("failed to close replaced peer connection: {e}");
                }
            });
        }
        if !login.is_valid().await {
            self.remove_session(&id).await;
            bail!("the login that opened session {id} has ended");
        }
        Ok(())
    }

    /// Closes every session whose login is no longer valid. Call after a
    /// logout, a password change or a change of the API token.
    pub async fn close_ended_sessions(&self) {
        let open: Vec<(Arc<str>, Login)> =
            self.sessions.read().await.values().map(|s| (s.id.clone(), s.login.clone())).collect();
        for (id, login) in open {
            if !login.is_valid().await {
                info!("Closing session {id}: its login has ended");
                self.remove_session(&id).await;
            }
        }
    }

    /// Makes `session_id` the current session and returns the one it replaces.
    pub async fn take_over(&self, session_id: Arc<str>) -> Option<Arc<str>> {
        let mut current = self.current_session.write().await;
        match current.replace(session_id.clone()) {
            Some(previous) if previous != session_id => Some(previous),
            _ => None,
        }
    }

    /// Removes a session and closes its peer connection. Every removal path goes
    /// through here: a session dropped without `close()` keeps its ICE agent, UDP
    /// sockets and interceptor tasks alive for the life of the process.
    pub async fn remove_session(&self, session_id: &str) -> Option<Session> {
        let removed = self.sessions.write().await.remove(session_id);
        if let Some(pc) = removed.as_ref().and_then(|s| s.peer_connection.clone()) {
            // Spawned: callers include the connection's own ICE state handler, and
            // closing from inside it would wait on itself. Closing twice is a no-op.
            tokio::spawn(async move {
                if let Err(e) = pc.close().await {
                    warn!("failed to close peer connection: {e}");
                }
            });
        }

        let mut current = self.current_session.write().await;
        if current.as_deref() == Some(session_id) {
            *current = None;
        }

        removed
    }

    pub async fn get_current_session(&self) -> Option<Arc<str>> {
        self.current_session.read().await.clone()
    }

    pub async fn get_session(&self, session_id: &str) -> Option<Session> {
        self.sessions.read().await.get(session_id).cloned()
    }

    pub async fn unregister_signaling(&self, session_id: &str) {
        self.signaling.write().await.remove(session_id);
    }

    pub async fn register_signaling(&self, session_id: &str, tx: mpsc::UnboundedSender<String>) {
        self.signaling.write().await.insert(session_id.to_string(), tx);
    }

    /// Queues a signaling message for a local WebSocket session. Returns false
    /// when the session has no local signaling channel (or it has closed).
    pub async fn send_signaling(&self, session_id: &str, message: String) -> bool {
        self.signaling.read().await.get(session_id).is_some_and(|tx| tx.send(message).is_ok())
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}
