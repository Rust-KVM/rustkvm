use super::device::{
    get_active_sessions, get_available_images, get_installed_version, get_network_state,
    get_system_state, get_usb_state, get_video_state, get_virtual_media_mount_info,
    is_cloud_connected, is_jiggler_enabled,
};
use super::manager::MqttManager;
use super::types::{
    AtxState, DcPowerState, MqttCloudState, MqttJigglerState, MqttNetworkState, MqttSessionsState,
    MqttUpdateState, MqttUsbState, MqttVirtualMediaState,
};

impl MqttManager {
    pub async fn publish_extended_states(&self) {
        self.publish_video_state().await;
        self.publish_usb_state().await;
        self.publish_cloud_state().await;
        self.publish_sessions_state().await;
        self.publish_jiggler_state().await;
        self.publish_network_state().await;
        self.publish_system_state().await;
        self.publish_virtual_media_state().await;
        self.publish_update_state().await;
    }

    pub async fn publish_video_state(&self) {
        if !self.is_connected() {
            return;
        }
        let state = get_video_state().await;
        self.publish_json(&self.topic("video/state"), &state, true).await;
    }

    pub async fn publish_usb_state(&self) {
        if !self.is_connected() {
            return;
        }
        let state = MqttUsbState { state: get_usb_state() };
        self.publish_json(&self.topic("usb/state"), &state, true).await;
    }

    pub async fn publish_cloud_state(&self) {
        if !self.is_connected() {
            return;
        }
        let state = MqttCloudState { connected: is_cloud_connected() };
        self.publish_json(&self.topic("cloud/state"), &state, true).await;
    }

    pub async fn publish_sessions_state(&self) {
        if !self.is_connected() {
            return;
        }
        let state = MqttSessionsState { active_sessions: get_active_sessions().await };
        self.publish_json(&self.topic("sessions/state"), &state, true).await;
    }

    pub async fn publish_jiggler_state(&self) {
        if !self.is_connected() {
            return;
        }
        let state = MqttJigglerState { enabled: is_jiggler_enabled().await };
        self.publish_json(&self.topic("jiggler/state"), &state, true).await;
    }

    pub async fn publish_network_state(&self) {
        if !self.is_connected() {
            return;
        }
        let net = get_network_state().await;
        let state = MqttNetworkState { ip_address: net.0, hostname: net.1 };
        self.publish_json(&self.topic("network/state"), &state, true).await;
    }

    pub async fn publish_system_state(&self) {
        if !self.is_connected() {
            return;
        }
        let state = get_system_state().await;
        self.publish_json(&self.topic("system/state"), &state, true).await;
    }

    pub async fn publish_virtual_media_state(&self) {
        if !self.is_connected() {
            return;
        }

        let (mounted_image, source) = get_virtual_media_mount_info();
        let state = MqttVirtualMediaState { mounted_image, source };

        self.publish_json(&self.topic("virtual_media/state"), &state, true).await;

        if self.enable_ha_discovery && self.enable_actions {
            let mut vm_options = get_available_images().await;
            if state.source == "url" {
                vm_options.push(state.mounted_image.clone());
            }

            let mut last_options = self.last_vm_options.lock().await;
            if *last_options != vm_options {
                *last_options = vm_options.clone();
                drop(last_options);

                self.publish_virtual_media_options(&vm_options).await;
            }
        }
    }

    pub async fn publish_update_state(&self) {
        if !self.is_connected() {
            return;
        }
        let state = MqttUpdateState { installed_version: get_installed_version() };
        self.publish_json(&self.topic("update/state"), &state, true).await;
    }

    pub async fn publish_dc_state(&self, state: &DcPowerState) {
        if !self.is_connected() {
            return;
        }
        self.publish_json(&self.topic("dc/state"), state, true).await;
    }

    pub async fn publish_atx_state(&self, state: &AtxState) {
        if !self.is_connected() {
            return;
        }
        self.publish_json(&self.topic("atx/state"), state, true).await;
    }
}
