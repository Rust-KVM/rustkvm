use std::time::Duration;

use anyhow::{Result, bail};
use rumqttc::QoS;
use tracing::{error, info, warn};

use super::device::{
    NO_MEDIA, is_virtual_media_mounted, mount_with_storage, press_atx_power_button,
    press_atx_reset_button, reboot_device, set_dc_power_state, set_dc_restore_state,
    set_jiggler_state, unmount_image,
};
use super::manager::MqttManager;

/// Commands arrive on `<base topic>/<command>/set`.
const COMMANDS: [&str; 8] = [
    "dc_power",
    "dc_restore",
    "atx_power_short",
    "atx_power_long",
    "atx_reset",
    "jiggler",
    "reboot",
    "virtual_media",
];

impl MqttManager {
    pub(super) async fn subscribe_commands(&self) {
        for command in COMMANDS {
            let topic = self.topic(&format!("{command}/set"));
            if let Err(e) = self.client.subscribe(&topic, QoS::AtLeastOnce).await {
                error!("Failed to subscribe to topic {}: {}", topic, e);
            }
        }
        info!("subscribed to command topics");
    }

    pub(super) async fn handle_command(&self, topic: &str, payload: &str) {
        let command = topic
            .strip_prefix(self.base_topic.as_str())
            .and_then(|path| path.strip_prefix('/'))
            .and_then(|path| path.strip_suffix("/set"))
            .unwrap_or(topic);
        if !self.enable_actions {
            warn!(command, "MQTT command rejected: actions are disabled");
            return;
        }
        info!(command, payload, "received MQTT command");
        if let Err(e) = run_command(command, payload).await {
            error!(command, payload, "MQTT command failed: {e:#}");
        }

        // Home Assistant shows the old value until the new state arrives.
        match command {
            "jiggler" => self.publish_jiggler_state().await,
            "virtual_media" => self.publish_virtual_media_state().await,
            _ => self.publish_extension_state().await,
        }
    }
}

async fn run_command(command: &str, payload: &str) -> Result<()> {
    match command {
        "dc_power" => set_dc_power_state(on_off(payload)?).await,
        "dc_restore" => {
            let state = match payload.to_lowercase().as_str() {
                "off" => 0,
                "on" => 1,
                "last_state" => 2,
                _ => bail!("expected off, on or last_state"),
            };
            set_dc_restore_state(state).await
        }
        "atx_power_short" => press_atx_power_button(Duration::from_millis(200)).await,
        "atx_power_long" => press_atx_power_button(Duration::from_secs(5)).await,
        "atx_reset" => press_atx_reset_button(Duration::from_millis(500)).await,
        "jiggler" => set_jiggler_state(on_off(payload)?).await,
        "reboot" => {
            reboot_device();
            Ok(())
        }
        "virtual_media" => select_virtual_media(payload).await,
        _ => bail!("unknown command"),
    }
}

fn on_off(payload: &str) -> Result<bool> {
    match payload.to_uppercase().as_str() {
        "ON" => Ok(true),
        "OFF" => Ok(false),
        _ => bail!("expected ON or OFF"),
    }
}

async fn select_virtual_media(name: &str) -> Result<()> {
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        bail!("invalid filename");
    }
    if name == NO_MEDIA || is_virtual_media_mounted() {
        unmount_image().await?;
    }
    if name != NO_MEDIA {
        mount_with_storage(name).await?;
    }
    Ok(())
}
