use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// Holds the broker password, so it must not derive `Debug`.
#[derive(Clone, Serialize, Deserialize)]
pub struct MqttConfig {
    pub enabled: bool,
    pub broker: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    #[serde(default = "default_base_topic")]
    pub base_topic: String,
    pub use_tls: bool,
    pub tls_insecure: bool,
    pub enable_ha_discovery: bool,
    pub enable_actions: bool,
}

fn default_base_topic() -> String {
    "rustkvm".to_string()
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            broker: String::new(),
            port: 1883,
            username: String::new(),
            password: String::new(),
            base_topic: "rustkvm".to_string(),
            use_tls: false,
            tls_insecure: false,
            enable_ha_discovery: true,
            enable_actions: false,
        }
    }
}

pub(super) fn validate_base_topic(topic: &str) -> Result<()> {
    if topic.is_empty() {
        bail!("base topic must not be empty");
    }
    if topic.contains(['+', '#']) {
        bail!("base topic must not contain MQTT wildcards (+ or #)");
    }
    if topic.contains(' ') {
        bail!("base topic must not contain spaces");
    }
    Ok(())
}

#[derive(Serialize)]
pub(super) struct MqttStatusPayload {
    pub online: bool,
}

#[derive(Serialize)]
pub(super) struct MqttVideoState {
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub width: u32,
    pub height: u32,
    #[serde(rename = "fps")]
    pub fps: f64,
}

#[derive(Serialize)]
pub(super) struct MqttUsbState {
    pub state: String,
}

#[derive(Serialize)]
pub(super) struct MqttCloudState {
    pub connected: bool,
}

#[derive(Serialize)]
pub(super) struct MqttSessionsState {
    pub active_sessions: u32,
}

#[derive(Serialize)]
pub(super) struct MqttJigglerState {
    pub enabled: bool,
}

#[derive(Serialize)]
pub(super) struct MqttNetworkState {
    pub ip_address: String,
    pub hostname: String,
}

/// The device has no update channel, so it reports only what it runs. Home Assistant shows
/// the update entity as "unknown" until a `latest_version` is published.
#[derive(Serialize)]
pub(super) struct MqttUpdateState {
    pub installed_version: String,
}

#[derive(Serialize)]
pub(super) struct MqttSystemState {
    pub cpu_load: f64,
    pub temperature: f64,
    pub memory_used: u64,
    pub memory_total: u64,
    pub storage_used: i64,
    pub storage_free: i64,
}

#[derive(Serialize)]
pub(super) struct MqttVirtualMediaState {
    pub mounted_image: String,
    pub source: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttStatusResponse {
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttTestResult {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
