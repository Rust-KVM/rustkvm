use std::sync::Arc;

use once_cell::sync::Lazy;

use super::handlers::{hid, media, network, system, usb};
use super::registry::RpcRegistry;

static DEFAULT_REGISTRY: Lazy<Arc<RpcRegistry>> = Lazy::new(|| Arc::new(create_default_registry()));

pub fn default_registry() -> Arc<RpcRegistry> {
    DEFAULT_REGISTRY.clone()
}

pub fn create_default_registry() -> RpcRegistry {
    let mut registry = RpcRegistry::new();

    registry.register_no_params("ping", system::ping);
    registry.register_no_params("getDeviceID", system::get_device_id);
    registry.register_no_params("getFailsafeMode", system::get_failsafe_mode);
    registry.register_async_no_params("restartVideoPipeline", crate::video::restart_video_pipeline);
    registry.register_async_no_params("getHealth", || async {
        Ok(crate::observability::health::health_report().await)
    });
    registry.register_typed("reboot", system::reboot);

    registry.register_no_params("getStreamQualityFactor", media::get_stream_quality_factor);
    registry.register_typed("setStreamQualityFactor", media::set_stream_quality_factor);
    registry.register_async_no_params("getAutoUpdateState", system::get_auto_update_state);
    registry.register_async_typed("setAutoUpdateState", system::set_auto_update_state);

    registry.register_no_params("getEDID", media::get_edid);
    registry.register_typed("setEDID", media::set_edid);

    registry.register_async_no_params("getAudioConfig", media::get_audio_config);
    registry.register_async_typed("setAudioConfig", media::set_audio_config);
    registry.register_async_no_params("getHostDisplayIdleMode", media::get_host_display_idle_mode);
    registry.register_async_typed("setHostDisplayIdleMode", media::set_host_display_idle_mode);

    registry.register_no_params("getUsbDevices", usb::get_usb_devices);
    registry.register_typed("setUsbDevices", usb::set_usb_devices);
    registry.register_typed("setUsbDeviceState", usb::set_usb_device_state);
    registry.register_no_params("getUsbEmulationState", usb::get_usb_emulation_state);
    registry.register_async_typed("setUsbEmulationState", usb::set_usb_emulation_state);

    registry.register_typed("keyboardReport", hid::keyboard_report);
    registry.register_typed("absMouseReport", hid::abs_mouse_report);
    registry.register_typed("relMouseReport", hid::rel_mouse_report);
    registry.register_typed("wheelReport", hid::wheel_report);
    registry.register_async_no_params("wakeHost", hid::wake_host);
    registry.register_async_no_params("getKeyboardLayout", hid::get_keyboard_layout);
    registry.register_async_typed("setKeyboardLayout", hid::set_keyboard_layout);
    registry.register_no_params("getKeyboardLedState", hid::get_keyboard_led_state);
    registry.register_no_params("getKeyDownState", hid::get_key_down_state);
    registry.register_typed("keypressReport", hid::keypress_report);

    registry.register_no_params("getUSBState", usb::get_usb_state);
    registry.register_no_params("getUsbConfig", usb::get_usb_config);
    registry.register_typed("setUsbConfig", usb::set_usb_config);

    registry.register_no_params("getUpdateStatus", system::get_update_status);
    registry.register_async_no_params("getLocalVersion", system::get_local_version);
    registry.register_no_params("isUpdatePending", system::is_update_pending);
    registry.register_async_no_params("getApiTokenState", || async {
        Ok(crate::config::get_config_manager().api_token_state().await)
    });
    registry.register_async_no_params("createApiToken", || async {
        let token = crate::config::get_config_manager().create_api_token().await?;
        Ok(serde_json::json!({ "token": token }))
    });
    registry.register_async_no_params("revokeApiToken", || {
        crate::config::get_config_manager().revoke_api_token()
    });
    registry.register_async_no_params("getDevChannelState", system::get_dev_channel_state);
    registry.register_async_typed("setDevChannelState", system::set_dev_channel_state);

    registry.register_async_no_params("getTLSState", crate::tls::get_tls_state);
    registry.register_async_typed("setTLSState", system::set_tls_state);

    registry.register_async_no_params("getKeyboardMacros", hid::get_keyboard_macros);
    registry.register_async_typed("setKeyboardMacros", hid::set_keyboard_macros);

    registry.register_async_no_params("getCloudState", network::get_cloud_state);
    registry.register_typed("setCloudState", network::set_cloud_state);
    registry.register_async_no_params("deregisterDevice", network::deregister_device);
    registry.register_async_no_params("resetConfig", system::reset_config);
    registry.register_async_typed("setCloudUrl", network::set_cloud_url);

    registry.register_no_params("getNetworkState", network::get_network_state);
    registry.register_async_no_params("getNetworkSettings", network::get_network_settings);
    registry.register_async_typed("setNetworkSettings", network::set_network_settings);
    registry.register_async_no_params("renewDHCPLease", network::renew_dhcp_lease);
    registry.register_no_params("getNetworkIpAddress", network::get_network_ip_address);
    registry.register_typed("setNetworkIpAddress", network::set_network_ip_address);
    registry.register_no_params("getDisplayState", media::get_display_state);

    registry.register_async_no_params("getLocalLoopbackOnly", network::get_local_loopback_only);
    registry.register_async_typed("setLocalLoopbackOnly", network::set_local_loopback_only);

    registry.register_async_no_params("getWakeOnLanDevices", network::get_wake_on_lan_devices);
    registry.register_async_typed("setWakeOnLanDevices", network::set_wake_on_lan_devices);
    registry.register_async_typed("sendWOLMagicPacket", network::send_wol_magic_packet);

    registry.register_no_params("getVirtualMediaState", media::get_virtual_media_state);
    registry.register_async_no_params("getVideoState", media::get_video_state);

    registry.register_async_typed("mountWithHTTP", media::mount_with_http);
    registry.register_async_typed("mountWithWebRTC", media::mount_with_webrtc);
    registry.register_async_typed("mountWithStorage", media::mount_with_storage);
    registry.register_async_no_params("unmountImage", media::unmount_image);
    registry.register_async_typed("setMassStorageMode", media::set_mass_storage_mode);
    registry.register_async_no_params("getMassStorageMode", media::get_mass_storage_mode);
    registry.register_async_typed("checkMountUrl", media::check_mount_url);

    registry.register_async_typed("startStorageFileUpload", media::start_storage_file_upload);
    registry.register_async_no_params("listStorageFiles", media::list_storage_files);
    registry.register_async_typed("deleteStorageFile", media::delete_storage_file);
    registry.register_async_no_params("getStorageSpace", media::get_storage_space);
    registry.register_async_typed("mountBuiltInImage", media::mount_built_in_image);
    registry.register_async_typed("rpcMountBuiltInImage", media::mount_built_in_image);

    registry.register_async_no_params("getSSHKeyState", system::get_ssh_key_state);
    registry.register_async_typed("setSSHKeyState", system::set_ssh_key_state);
    registry.register_async_no_params("getDevModeState", system::get_dev_mode_state_handler);
    registry.register_async_typed("setDevModeState", system::set_dev_mode_state_handler);

    registry.register_async_no_params("getVideoLogStatus", media::get_video_log_status);

    registry.register_no_params("getUpdateStatusChannel", system::get_update_status_channel);
    registry.register_async_no_params("checkUpdateComponents", system::check_update_components);
    registry.register_async_no_params("tryUpdate", system::try_update);
    registry.register_async_no_params("tryUpdateComponents", system::try_update_components);
    registry.register_async_no_params("factoryReset", system::factory_reset);

    registry.register_async_no_params("getDefaultLogLevel", system::get_default_log_level);
    registry.register_async_typed("setDefaultLogLevel", system::set_default_log_level);
    registry.register_typed("emitTestLog", system::emit_test_log);
    registry.register_typed("getRecentLogs", system::get_recent_logs);
    registry.register_async_typed("readScreenText", crate::vision::read_screen_text);
    registry.register_async_typed("findScreenText", crate::vision::find_screen_text);
    registry.register_async_typed("waitForText", crate::vision::wait_for_text);
    registry.register_async_typed("waitScreenStable", crate::vision::wait_screen_stable);
    registry.register_no_params("getTimezone", system::get_timezone);
    registry.register_no_params("getTimezones", system::get_timezones);

    registry.register_async_typed("getPublicIPAddresses", network::get_public_ip_addresses);
    registry.register_async_no_params("checkPublicIPAddresses", network::check_public_ip_addresses);

    registry.register_no_params("getDCPowerState", system::get_dc_power_state);
    registry.register_async_typed("setDCPowerState", system::set_dc_power_state);
    registry.register_async_typed("setDCRestoreState", system::set_dc_restore_state);
    registry.register_no_params("getATXState", system::get_atx_state);
    registry.register_async_typed("setATXPowerAction", system::set_atx_power_action);
    registry.register_async_no_params("getActiveExtension", system::get_active_extension);
    registry.register_async_typed("setActiveExtension", system::set_active_extension);

    registry.register_async_no_params("getJigglerState", system::get_jiggler_state);
    registry.register_async_typed("setJigglerState", system::set_jiggler_state);
    registry.register_no_params("getJigglerConfig", system::get_jiggler_config);
    registry.register_async_typed("setJigglerConfig", system::set_jiggler_config);

    registry.register_async_no_params("getTailscaleStatus", network::get_tailscale_status);

    registry.register_async_no_params("getMqttSettings", system::get_mqtt_settings);
    registry.register_async_typed("setMqttSettings", system::set_mqtt_settings);
    registry.register_async_no_params("getMqttStatus", system::get_mqtt_status);
    registry.register_async_typed("testMqttConnection", system::test_mqtt_connection);

    registry.register_async_typed("executeKeyboardMacro", hid::execute_keyboard_macro);
    registry.register_async_no_params("cancelKeyboardMacro", hid::cancel_keyboard_macro);
    registry.register_async_typed("typeText", hid::type_text);
    registry.register_async_typed("pressCombo", hid::press_combo);
    registry.register_async_typed("mouseMove", hid::mouse_move);
    registry.register_async_typed("mouseClick", hid::mouse_click);

    registry
}
