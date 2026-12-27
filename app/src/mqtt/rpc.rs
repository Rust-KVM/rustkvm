use std::time::Duration;

use anyhow::{Result, anyhow, bail};

use super::device::get_device_id;
use super::lifecycle::{get_mqtt_config, mqtt_status, restart_mqtt, save_mqtt_config};
use super::manager::connect_options;
use super::types::{MqttConfig, MqttStatusResponse, MqttTestResult, validate_base_topic};

const PASSWORD_MASK: &str = "********";
const TEST_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn rpc_get_mqtt_settings() -> Result<MqttConfig> {
    let mut cfg = get_mqtt_config().await;
    if !cfg.password.is_empty() {
        cfg.password = PASSWORD_MASK.to_string();
    }
    Ok(cfg)
}

/// Replaces the mask with the stored password. Only for the broker it was entered for:
/// otherwise a client that may change settings could read the password by pointing the
/// device at a broker of its own.
fn unmask_password(settings: &mut MqttConfig, stored: &MqttConfig) -> Result<()> {
    if settings.password != PASSWORD_MASK {
        return Ok(());
    }
    if settings.broker != stored.broker && !stored.password.is_empty() {
        bail!("the broker address changed, enter the password again");
    }
    settings.password = stored.password.clone();
    Ok(())
}

pub async fn rpc_set_mqtt_settings(mut settings: MqttConfig) -> Result<()> {
    if settings.enabled && settings.broker.is_empty() {
        return Err(anyhow!("broker address is required when MQTT is enabled"));
    }
    if settings.port == 0 {
        settings.port = 1883;
    }
    if settings.base_topic.is_empty() {
        settings.base_topic = "rustkvm".to_string();
    }
    validate_base_topic(&settings.base_topic)?;

    let old = get_mqtt_config().await;
    unmask_password(&mut settings, &old)?;
    save_mqtt_config(&settings).await?;

    // Retained messages that the new client will not overwrite would stay on the broker.
    let clear_topics = !settings.enabled
        || old.broker != settings.broker
        || old.base_topic != settings.base_topic
        || (old.enable_ha_discovery && !settings.enable_ha_discovery);
    restart_mqtt(&settings, clear_topics).await
}

pub async fn rpc_get_mqtt_status() -> MqttStatusResponse {
    mqtt_status().await
}

/// Connects to the broker and logs in, without publishing anything.
async fn try_connect(mut settings: MqttConfig) -> Result<()> {
    if settings.broker.is_empty() {
        bail!("broker address is required");
    }
    unmask_password(&mut settings, &get_mqtt_config().await)?;

    let client_id = format!("rustkvm-{}-test", get_device_id());
    let options = connect_options(&settings, client_id).await;
    let (_client, mut eventloop) = rumqttc::AsyncClient::new(options, 1);
    // The first event is the broker accepting the login; anything else is an error.
    tokio::time::timeout(TEST_TIMEOUT, eventloop.poll())
        .await
        .map_err(|_| anyhow!("connection timed out"))??;
    Ok(())
}

pub async fn rpc_test_mqtt_connection(settings: MqttConfig) -> Result<MqttTestResult> {
    Ok(match try_connect(settings).await {
        Ok(()) => MqttTestResult { success: true, error: None },
        Err(e) => MqttTestResult { success: false, error: Some(e.to_string()) },
    })
}
