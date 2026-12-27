use std::io::ErrorKind;

use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::RwLock;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error, Message};
use tracing::{debug, error, info, warn};

use super::oidc::OidcAuthenticator;
use super::types::WebRTCSessionRequest;
use crate::config::get_config_manager;

static CLOUD_WS_TX: tokio::sync::OnceCell<
    RwLock<Option<tokio::sync::mpsc::UnboundedSender<Message>>>,
> = tokio::sync::OnceCell::const_new();

pub async fn cloud_ws_set_tx(tx: Option<tokio::sync::mpsc::UnboundedSender<Message>>) {
    let cell = CLOUD_WS_TX.get_or_init(|| async { RwLock::new(None) }).await;
    *cell.write().await = tx;
}

pub async fn cloud_ws_send_json(value: &serde_json::Value) -> anyhow::Result<()> {
    let cell = CLOUD_WS_TX.get_or_init(|| async { RwLock::new(None) }).await;
    if let Some(tx) = cell.read().await.as_ref() {
        let _ = tx.send(Message::Text(value.to_string().as_str().into()));
        Ok(())
    } else {
        anyhow::bail!("cloud ws tx not available")
    }
}

pub struct CloudWebSocketClient {
    url: String,
    token: String,
    device_id: String,
    write_tx: Option<tokio::sync::mpsc::UnboundedSender<Message>>,
    /// The session negotiated last over this socket, which the ICE candidates
    /// that follow its offer belong to.
    session_id: parking_lot::Mutex<Option<String>>,
}

impl CloudWebSocketClient {
    pub fn new(url: String, token: String, device_id: String) -> Self {
        Self { url, token, device_id, write_tx: None, session_id: parking_lot::Mutex::new(None) }
    }

    pub async fn connect(&mut self) -> Result<()> {
        let ws_url = self.url.replace("https://", "wss://").replace("http://", "ws://");
        info!("Connecting to cloud WebSocket: {}", ws_url);

        let mut req = ws_url.clone().into_client_request()?;
        {
            let headers = req.headers_mut();
            headers.insert("X-Device-ID", HeaderValue::from_str(&self.device_id)?);
            headers.insert("X-App-Version", HeaderValue::from_static(env!("CARGO_PKG_VERSION")));
            headers
                .insert("Authorization", HeaderValue::from_str(&format!("Bearer {}", self.token))?);
        }

        let (ws_stream, _) = connect_async(req).await?;
        let (write, read) = ws_stream.split();

        let (write_tx, mut write_rx) = tokio::sync::mpsc::unbounded_channel::<Message>();
        self.write_tx = Some(write_tx.clone());
        cloud_ws_set_tx(Some(write_tx.clone())).await;

        let mut w = write;
        let write_task = tokio::spawn(async move {
            while let Some(msg) = write_rx.recv().await {
                if let Err(e) = w.send(msg).await {
                    error!("Failed to send message to cloud: {}", e);
                    break;
                }
            }
        });

        let mut read_handle = read;
        while let Some(msg) = read_handle.next().await {
            match msg {
                Ok(msg) => match msg {
                    Message::Text(text) => {
                        if let Err(e) = self.handle_message(&text).await {
                            error!("Failed to handle message: {}", e);
                        }
                    }
                    Message::Close(_) => {
                        info!("WebSocket connection closed by server");
                        break;
                    }
                    Message::Ping(data) => {
                        if let Some(tx) = &self.write_tx {
                            let _ = tx.send(Message::Pong(data));
                        }
                    }
                    _ => {}
                },
                Err(e) => match &e {
                    Error::Io(io_err) if io_err.kind() == ErrorKind::UnexpectedEof => {
                        info!(
                            "WebSocket connection closed by peer without close_notify (UnexpectedEof)"
                        );
                        break;
                    }
                    Error::ConnectionClosed => {
                        info!("WebSocket connection closed by peer");
                        break;
                    }
                    _ => {
                        error!("WebSocket error: {}", e);
                        return Err(e.into());
                    }
                },
            }
        }

        write_task.abort();
        cloud_ws_set_tx(None).await;
        Ok(())
    }

    #[tracing::instrument(skip_all, name = "cloud_ws_message")]
    async fn handle_message(&self, message: &str) -> Result<()> {
        let parsed: Value = serde_json::from_str(message).map_err(|e| {
            error!("Failed to parse WebSocket message: {}", e);
            anyhow::anyhow!("Invalid JSON message: {}", e)
        })?;

        if let Some(msg_type) = parsed.get("type").and_then(|v| v.as_str()) {
            match msg_type {
                "ping" => {
                    debug!("Received ping from cloud");
                    self.send_pong().await?;
                }
                "offer" => {
                    info!("Received offer from cloud");
                    self.handle_session_request(&parsed).await?;
                }
                "new-ice-candidate" => {
                    if let Some(data) = parsed.get("data") {
                        let candidate_json = serde_json::to_string(data)?;
                        use crate::web::get_global_app_state;
                        let app_state = get_global_app_state();
                        let session_id = self.session_id.lock().clone();
                        if let Some(session_id) = session_id {
                            if let Some(session) = app_state.get_session(&session_id).await {
                                if let Err(e) = session.add_ice_candidate(&candidate_json).await {
                                    warn!("Failed to add ICE candidate: {}", e);
                                }
                            } else {
                                warn!("No session found for ICE candidate");
                            }
                        } else {
                            warn!("No cloud session for ICE candidate");
                        }
                    }
                }
                "session_request" => {
                    info!("Received session request from cloud");
                    self.handle_session_request(&parsed).await?;
                }
                "session_close" => {
                    info!("Received session close request from cloud");
                    self.handle_session_close(&parsed).await?;
                }
                "error" => {
                    error!("Received error from cloud: {}", parsed);
                    self.handle_cloud_error(&parsed).await?;
                }
                _ => {
                    warn!("Unknown message type from cloud: {}", msg_type);
                }
            }
        }

        Ok(())
    }

    async fn handle_session_request(&self, message: &Value) -> Result<()> {
        info!("Handling cloud session request");

        if let Some(data) = message.get("data") {
            let request: WebRTCSessionRequest = serde_json::from_value(data.clone())?;

            if let Some(oidc_token) = &request.oidc_google {
                let oidc_auth = OidcAuthenticator::new().await?;
                let google_identity = oidc_auth.verify_token_skip_client_id(oidc_token).await?;

                let config_manager = get_config_manager();
                let cfg = config_manager.get().await;
                let expected = cfg
                    .google_identity
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Cloud identity not configured"))?;
                if expected != &google_identity {
                    return Err(anyhow::anyhow!("Google identity mismatch"));
                }
                debug!("OIDC token verified and identity matched for cloud session");
            }

            self.create_cloud_webrtc_session(request).await?;
        }

        Ok(())
    }

    async fn create_cloud_webrtc_session(&self, request: WebRTCSessionRequest) -> Result<()> {
        use crate::web::get_global_app_state;
        use crate::webrtc::{SessionConfig, new_session};

        info!("Creating cloud WebRTC session");

        let app_state = get_global_app_state().clone();

        let session_config = SessionConfig {
            ice_servers: Some(request.ice_servers),
            local_ip: request.ip.and_then(|ip| ip.parse().ok()),
            is_cloud: true,
            app_state: app_state.clone(),
        };

        let session_id = uuid::Uuid::new_v4().to_string();

        let session = new_session(session_config, session_id.clone()).await.map_err(|e| {
            error!("Failed to create cloud WebRTC session: {}", e);
            anyhow::anyhow!("Failed to create WebRTC session: {}", e)
        })?;

        app_state.add_session(session.clone()).await;
        *self.session_id.lock() = Some(session_id);

        let answer = match session.exchange_offer(&request.sd, false).await {
            Ok(answer) => answer,
            Err(e) => {
                error!("Failed to exchange SDP offer: {}", e);
                app_state.remove_session(&session.id).await;
                anyhow::bail!("Failed to exchange SDP offer: {e}");
            }
        };

        self.send_session_response(&answer, &session.id).await?;

        info!("Cloud WebRTC session created successfully with id: {}", session.id);
        Ok(())
    }

    async fn send_session_response(&self, answer: &str, _session_id: &str) -> Result<()> {
        let response = json!({
            "type": "answer",
            "data": answer,
        });

        info!("Sending session response to cloud: {}", response);

        if let Some(tx) = &self.write_tx {
            let message = Message::Text(response.to_string().as_str().into());
            tx.send(message)
                .map_err(|_| anyhow::anyhow!("Failed to send session response to cloud"))?;
            info!("Session response sent to cloud successfully");
        } else {
            return Err(anyhow::anyhow!("WebSocket write channel not available"));
        }

        Ok(())
    }

    async fn send_pong(&self) -> Result<()> {
        let pong_message = json!({
            "type": "pong",
            "timestamp": chrono::Utc::now().timestamp()
        });

        if let Some(tx) = &self.write_tx {
            let message = Message::Text(pong_message.to_string().as_str().into());
            tx.send(message).map_err(|_| anyhow::anyhow!("Failed to send pong to cloud"))?;
            debug!("Sent pong to cloud");
        }

        Ok(())
    }

    async fn handle_session_close(&self, message: &Value) -> Result<()> {
        use crate::web::get_global_app_state;

        if let Some(session_id) =
            message.get("data").and_then(|data| data.get("session_id")).and_then(|id| id.as_str())
        {
            info!("Closing session: {}", session_id);

            let app_state = get_global_app_state();
            if let Some(_session) = app_state.remove_session(session_id).await {
                info!("Session {} closed successfully", session_id);

                self.send_session_close_confirmation(session_id).await?;
            } else {
                warn!("Session {} not found for closing", session_id);
            }
        } else {
            warn!("Invalid session close request: missing session_id");
        }

        Ok(())
    }

    async fn send_session_close_confirmation(&self, session_id: &str) -> Result<()> {
        let response = json!({
            "type": "session_close_confirmation",
            "data": {
                "session_id": session_id,
                "status": "closed"
            }
        });

        if let Some(tx) = &self.write_tx {
            let message = Message::Text(response.to_string().as_str().into());
            tx.send(message)
                .map_err(|_| anyhow::anyhow!("Failed to send session close confirmation"))?;
            info!("Session close confirmation sent to cloud");
        }

        Ok(())
    }

    async fn handle_cloud_error(&self, message: &Value) -> Result<()> {
        if let Some(error_data) = message.get("data") {
            let error_msg =
                error_data.get("message").and_then(|m| m.as_str()).unwrap_or("Unknown error");
            let error_code = error_data.get("code").and_then(|c| c.as_str()).unwrap_or("unknown");

            error!("Cloud error [{}]: {}", error_code, error_msg);

            match error_code {
                "auth_failed" => {
                    error!("Authentication failed with cloud");
                }
                "session_not_found" => {
                    warn!("Cloud requested non-existent session");
                }
                _ => {
                    warn!("Unhandled cloud error: {}", error_msg);
                }
            }
        }

        Ok(())
    }
}
