use std::path::Path;

use anyhow::{Context, Result};
use tokio::sync::Mutex;
use tracing::{info, warn};

use super::device::get_device_id;
use super::manager::Connection;
use super::types::{MqttConfig, MqttStatusResponse};

const MQTT_CONFIG_PATH: &str = "/userdata/rustkvm/mqtt-config.toml";

/// Held while the client is replaced, so two settings changes cannot leave two clients running.
static CONNECTION: Mutex<Option<Connection>> = Mutex::const_new(None);

pub(super) async fn save_mqtt_config(cfg: &MqttConfig) -> Result<()> {
    let data = toml::to_string_pretty(cfg).context("Failed to serialize MQTT config to TOML")?;
    crate::config::persistence::write_atomic_secret(Path::new(MQTT_CONFIG_PATH), data.as_bytes())
        .await
        .context("Failed to write MQTT config file")?;
    info!("MQTT configuration saved");
    Ok(())
}

pub(super) async fn get_mqtt_config() -> MqttConfig {
    match tokio::fs::read_to_string(MQTT_CONFIG_PATH).await {
        Ok(data) => toml::from_str(&data).unwrap_or_else(|e| {
            warn!("Failed to parse MQTT TOML config: {}, using defaults", e);
            MqttConfig::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => MqttConfig::default(),
        Err(e) => {
            warn!("Failed to read MQTT config file: {}, using defaults", e);
            MqttConfig::default()
        }
    }
}

pub async fn start_mqtt() {
    if let Err(e) = restart_mqtt(&get_mqtt_config().await, false).await {
        warn!("failed to start MQTT: {}", e);
    }
}

/// Replaces the running client. `clear_topics` removes what the old one left on its broker.
pub(super) async fn restart_mqtt(settings: &MqttConfig, clear_topics: bool) -> Result<()> {
    let mut connection = CONNECTION.lock().await;
    if let Some(old) = connection.take() {
        old.close(clear_topics).await;
    }
    if !settings.enabled {
        info!("MQTT is disabled");
        return Ok(());
    }
    *connection = Some(Connection::open(settings, get_device_id()).await?);
    info!("MQTT started");
    Ok(())
}

pub(super) async fn mqtt_status() -> MqttStatusResponse {
    match CONNECTION.lock().await.as_ref() {
        Some(connection) => MqttStatusResponse {
            connected: connection.manager.is_connected(),
            error: Some(connection.manager.last_error()).filter(|e| !e.is_empty()),
        },
        None => MqttStatusResponse { connected: false, error: None },
    }
}
