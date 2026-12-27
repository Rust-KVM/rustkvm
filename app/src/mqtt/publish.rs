use super::device::{
    get_active_extension, get_active_sessions, get_available_images, get_current_atx_state,
    get_dc_state, get_installed_version, get_network_state, get_system_state, get_usb_state,
    get_video_state, get_virtual_media_state, is_cloud_connected, is_jiggler_enabled,
};
use super::manager::MqttManager;
use super::types::{
    MqttCloudState, MqttJigglerState, MqttSessionsState, MqttStatusPayload, MqttUpdateState,
    MqttUsbState,
};

impl MqttManager {
    pub(super) async fn publish_online(&self, online: bool) {
        self.publish_json(&self.topic("status"), &MqttStatusPayload { online }).await;
    }

    pub(super) async fn publish_states(&self) {
        self.publish_online(true).await;
        self.publish_extension_state().await;
        self.publish_json(&self.topic("video/state"), &get_video_state().await).await;
        let usb = MqttUsbState { state: get_usb_state() };
        self.publish_json(&self.topic("usb/state"), &usb).await;
        let cloud = MqttCloudState { connected: is_cloud_connected() };
        self.publish_json(&self.topic("cloud/state"), &cloud).await;
        let sessions = MqttSessionsState { active_sessions: get_active_sessions() };
        self.publish_json(&self.topic("sessions/state"), &sessions).await;
        self.publish_jiggler_state().await;
        self.publish_json(&self.topic("network/state"), &get_network_state().await).await;
        self.publish_json(&self.topic("system/state"), &get_system_state().await).await;
        self.publish_virtual_media_state().await;
        let update = MqttUpdateState { installed_version: get_installed_version() };
        self.publish_json(&self.topic("update/state"), &update).await;
    }

    pub(super) async fn publish_extension_state(&self) {
        match get_active_extension().await.as_str() {
            "atx-power" => {
                self.publish_json(&self.topic("atx/state"), &get_current_atx_state()).await;
            }
            "dc-power" => self.publish_json(&self.topic("dc/state"), &get_dc_state()).await,
            _ => {}
        }
    }

    pub(super) async fn publish_jiggler_state(&self) {
        let state = MqttJigglerState { enabled: is_jiggler_enabled().await };
        self.publish_json(&self.topic("jiggler/state"), &state).await;
    }

    pub(super) async fn publish_virtual_media_state(&self) {
        self.publish_json(&self.topic("virtual_media/state"), &get_virtual_media_state()).await;

        // The choices are part of the discovery message, so a changed list needs a new one.
        if self.enable_ha_discovery && self.enable_actions {
            let options = virtual_media_options().await;
            if *self.last_vm_options.lock() != options {
                self.publish_virtual_media_options(options).await;
            }
        }
    }
}

/// Home Assistant rejects a state that is not among the choices, so an image mounted from a
/// URL or a browser is listed as well.
pub(super) async fn virtual_media_options() -> Vec<String> {
    let mut options = get_available_images().await;
    let mounted = get_virtual_media_state().mounted_image;
    if !options.contains(&mounted) {
        options.push(mounted);
    }
    options
}
