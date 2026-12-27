use serde::Serialize;
use tracing::info;

use super::device::{
    get_active_extension, get_available_images, get_dc_state, get_network_config_url,
    get_sw_version_string,
};
use super::manager::MqttManager;

/// One Home Assistant entity. `state` and `command` are topics below the device's base
/// topic; an empty field is left out of the discovery message.
#[derive(Clone, Copy)]
struct Entity {
    component: &'static str,
    id: &'static str,
    /// Set only where the read-only form of a control has a different unique id.
    unique_id: &'static str,
    name: &'static str,
    state: &'static str,
    value: &'static str,
    command: &'static str,
    attributes: &'static str,
    device_class: &'static str,
    unit: &'static str,
    state_class: &'static str,
    icon: &'static str,
    category: &'static str,
    release_url: &'static str,
    /// Registered in Home Assistant, but switched off until the user enables it.
    disabled: bool,
}

const fn entity(component: &'static str, id: &'static str, name: &'static str) -> Entity {
    Entity {
        component,
        id,
        unique_id: id,
        name,
        state: "",
        value: "",
        command: "",
        attributes: "",
        device_class: "",
        unit: "",
        state_class: "",
        icon: "",
        category: "",
        release_url: "",
        disabled: false,
    }
}

const fn sensor(
    id: &'static str,
    name: &'static str,
    state: &'static str,
    value: &'static str,
) -> Entity {
    Entity { state, value, ..entity("sensor", id, name) }
}

const fn binary_sensor(
    id: &'static str,
    name: &'static str,
    state: &'static str,
    value: &'static str,
) -> Entity {
    Entity { state, value, ..entity("binary_sensor", id, name) }
}

/// An entity that takes commands. While actions are disabled its read-only form is
/// published instead; that is another Home Assistant component, so the unused one is removed.
struct Control {
    active: Entity,
    read_only: Option<Entity>,
}

const STATUS: &[Entity] = &[
    Entity {
        device_class: "connectivity",
        ..binary_sensor("online", "Online", "status", "{{ 'ON' if value_json.online else 'OFF' }}")
    },
    Entity {
        device_class: "connectivity",
        icon: "mdi:video-input-hdmi",
        ..binary_sensor(
            "video_signal",
            "Video Signal",
            "video/state",
            "{{ 'ON' if value_json.ready else 'OFF' }}",
        )
    },
    Entity {
        icon: "mdi:monitor",
        category: "diagnostic",
        disabled: true,
        ..sensor(
            "video_resolution",
            "Video Resolution",
            "video/state",
            "{{ value_json.width }}x{{ value_json.height }}",
        )
    },
    Entity {
        unit: "fps",
        state_class: "measurement",
        icon: "mdi:speedometer",
        category: "diagnostic",
        disabled: true,
        ..sensor("video_fps", "Video FPS", "video/state", "{{ value_json.fps | round(1) }}")
    },
    Entity {
        device_class: "connectivity",
        icon: "mdi:cloud",
        category: "diagnostic",
        ..binary_sensor(
            "cloud_connected",
            "Cloud Connected",
            "cloud/state",
            "{{ 'ON' if value_json.connected else 'OFF' }}",
        )
    },
    Entity {
        icon: "mdi:account-multiple",
        state_class: "measurement",
        ..sensor(
            "active_sessions",
            "Active Sessions",
            "sessions/state",
            "{{ value_json.active_sessions }}",
        )
    },
    Entity {
        device_class: "connectivity",
        icon: "mdi:usb",
        ..binary_sensor(
            "usb_state",
            "USB Connected",
            "usb/state",
            "{{ 'ON' if value_json.state == 'configured' else 'OFF' }}",
        )
    },
    Entity {
        icon: "mdi:ip-network",
        category: "diagnostic",
        disabled: true,
        ..sensor("ip_address", "IP Address", "network/state", "{{ value_json.ip_address }}")
    },
    Entity {
        icon: "mdi:dns",
        category: "diagnostic",
        disabled: true,
        ..sensor("hostname", "Hostname", "network/state", "{{ value_json.hostname }}")
    },
    Entity {
        state_class: "measurement",
        icon: "mdi:chip",
        category: "diagnostic",
        disabled: true,
        ..sensor("cpu_load", "CPU Load", "system/state", "{{ value_json.cpu_load | round(2) }}")
    },
    Entity {
        device_class: "temperature",
        unit: "°C",
        state_class: "measurement",
        category: "diagnostic",
        ..sensor(
            "temperature",
            "Temperature",
            "system/state",
            "{{ value_json.temperature | round(1) }}",
        )
    },
    Entity {
        unit: "MB",
        icon: "mdi:memory",
        state_class: "measurement",
        category: "diagnostic",
        disabled: true,
        ..sensor(
            "memory_used",
            "Memory Used",
            "system/state",
            "{{ (value_json.memory_used / 1048576) | round(1) }}",
        )
    },
    Entity {
        device_class: "data_size",
        unit: "MB",
        state_class: "measurement",
        category: "diagnostic",
        disabled: true,
        ..sensor(
            "storage_used",
            "Storage Used",
            "system/state",
            "{{ (value_json.storage_used / 1048576) | round(1) }}",
        )
    },
    Entity {
        device_class: "data_size",
        unit: "MB",
        state_class: "measurement",
        category: "diagnostic",
        disabled: true,
        ..sensor(
            "storage_free",
            "Storage Free",
            "system/state",
            "{{ (value_json.storage_free / 1048576) | round(1) }}",
        )
    },
];

const VIRTUAL_MEDIA_SENSOR: Entity = Entity {
    icon: "mdi:disc",
    attributes: "{{ {'source': value_json.source} | tojson }}",
    ..sensor(
        "virtual_media",
        "Virtual Media",
        "virtual_media/state",
        "{{ value_json.mounted_image }}",
    )
};
const VIRTUAL_MEDIA: Control = Control {
    active: Entity { component: "select", command: "virtual_media/set", ..VIRTUAL_MEDIA_SENSOR },
    read_only: Some(VIRTUAL_MEDIA_SENSOR),
};

const JIGGLER_SENSOR: Entity = Entity {
    icon: "mdi:mouse",
    ..binary_sensor(
        "jiggler",
        "Mouse Jiggler",
        "jiggler/state",
        "{{ 'ON' if value_json.enabled else 'OFF' }}",
    )
};
const JIGGLER: Control = Control {
    active: Entity { component: "switch", command: "jiggler/set", ..JIGGLER_SENSOR },
    read_only: Some(JIGGLER_SENSOR),
};

const REBOOT: Control = button(Entity {
    command: "reboot/set",
    device_class: "restart",
    icon: "mdi:restart",
    category: "config",
    ..entity("button", "reboot", "Reboot")
});

const FIRMWARE: Entity = Entity {
    device_class: "firmware",
    category: "config",
    state: "update/state",
    release_url: "https://github.com/Rust-KVM/rustkvm/releases",
    ..entity("update", "firmware", "Firmware")
};

const ATX_LEDS: &[Entity] = &[
    Entity {
        icon: "mdi:led-on",
        ..binary_sensor(
            "power_led",
            "ATX Power LED",
            "atx/state",
            "{{ 'ON' if value_json.power else 'OFF' }}",
        )
    },
    Entity {
        icon: "mdi:harddisk",
        ..binary_sensor(
            "hdd_led",
            "ATX HDD LED",
            "atx/state",
            "{{ 'ON' if value_json.hdd else 'OFF' }}",
        )
    },
];
const ATX_BUTTONS: &[Control] = &[
    button(Entity {
        command: "atx_power_short/set",
        icon: "mdi:power",
        ..entity("button", "atx_power_short", "ATX Power (Short Press)")
    }),
    button(Entity {
        command: "atx_power_long/set",
        icon: "mdi:power",
        ..entity("button", "atx_power_long", "ATX Power (Long Press)")
    }),
    button(Entity {
        command: "atx_reset/set",
        icon: "mdi:restart",
        ..entity("button", "atx_reset", "ATX Reset")
    }),
];

const DC_METERS: &[Entity] = &[
    Entity {
        device_class: "voltage",
        unit: "V",
        state_class: "measurement",
        ..sensor("voltage", "DC Voltage", "dc/state", "{{ value_json.voltage | round(2) }}")
    },
    Entity {
        device_class: "current",
        unit: "A",
        state_class: "measurement",
        ..sensor("current", "DC Current", "dc/state", "{{ value_json.current | round(3) }}")
    },
    Entity {
        device_class: "power",
        unit: "W",
        state_class: "measurement",
        ..sensor("power", "DC Power", "dc/state", "{{ value_json.power | round(2) }}")
    },
];

const DC_POWER_SENSOR: Entity = Entity {
    device_class: "power",
    icon: "mdi:power",
    ..binary_sensor("dc_power", "DC Power", "dc/state", "{{ 'ON' if value_json.isOn else 'OFF' }}")
};
const DC_POWER: Control = Control {
    active: Entity {
        component: "switch",
        command: "dc_power/set",
        device_class: "switch",
        ..DC_POWER_SENSOR
    },
    read_only: Some(DC_POWER_SENSOR),
};

const DC_RESTORE_SENSOR: Entity = Entity {
    unique_id: "dc_restore_ro",
    icon: "mdi:power-settings",
    ..sensor(
        "dc_restore",
        "Restore on Power Loss",
        "dc/state",
        "{% set rs = value_json.restoreState | int %}{% if rs == 0 %}off{% elif rs == 1 %}on{% elif rs == 2 %}last_state{% else %}unknown{% endif %}",
    )
};
const DC_RESTORE: Control = Control {
    active: Entity {
        component: "select",
        unique_id: "dc_restore",
        command: "dc_restore/set",
        category: "config",
        ..DC_RESTORE_SENSOR
    },
    read_only: Some(DC_RESTORE_SENSOR),
};

const fn button(active: Entity) -> Control {
    Control { active, read_only: None }
}

#[derive(Serialize)]
pub(super) struct HaDevice {
    identifiers: [String; 1],
    name: String,
    manufacturer: &'static str,
    model: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    sw_version: String,
    serial_number: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    configuration_url: String,
}

/// Discovery message, see <https://www.home-assistant.io/integrations/mqtt/>.
#[derive(Serialize)]
struct Discovery<'a> {
    name: &'a str,
    unique_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    state_topic: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_topic: Option<String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    value_template: &'a str,
    availability_topic: String,
    availability_template: &'a str,
    device: &'a HaDevice,
    #[serde(skip_serializing_if = "str::is_empty")]
    device_class: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    unit_of_measurement: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    state_class: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload_on: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload_off: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload_press: Option<&'a str>,
    #[serde(skip_serializing_if = "str::is_empty")]
    icon: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    entity_category: &'a str,
    default_entity_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled_by_default: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    json_attributes_topic: Option<String>,
    #[serde(skip_serializing_if = "str::is_empty")]
    json_attributes_template: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    options: Option<&'a [String]>,
    #[serde(skip_serializing_if = "str::is_empty")]
    release_url: &'a str,
}

impl MqttManager {
    fn ha_device(&self) -> HaDevice {
        HaDevice {
            identifiers: [self.device_id.clone()],
            name: format!("RustKVM {}", self.device_id),
            manufacturer: "RustKVM",
            model: "RustKVM",
            sw_version: get_sw_version_string(),
            serial_number: self.device_id.clone(),
            configuration_url: get_network_config_url(),
        }
    }

    fn discovery_topic(&self, entity: &Entity) -> String {
        format!(
            "homeassistant/{}/rustkvm_{}/{}/config",
            entity.component, self.device_id, entity.id
        )
    }

    /// `options` are the choices of a `select`; other components ignore them.
    async fn publish_entity(&self, entity: &Entity, device: &HaDevice, options: &[String]) {
        let topic = |path: &str| (!path.is_empty()).then(|| self.topic(path));
        let is = |component: &str| entity.component == component;
        let payload = Discovery {
            name: entity.name,
            unique_id: format!("rustkvm_{}_{}", self.device_id, entity.unique_id),
            state_topic: topic(entity.state),
            command_topic: topic(entity.command),
            value_template: entity.value,
            availability_topic: self.topic("status"),
            availability_template: "{{ 'online' if value_json.online else 'offline' }}",
            device,
            device_class: entity.device_class,
            unit_of_measurement: entity.unit,
            state_class: entity.state_class,
            payload_on: is("switch").then_some("ON"),
            payload_off: is("switch").then_some("OFF"),
            payload_press: is("button").then_some("PRESS"),
            icon: entity.icon,
            entity_category: entity.category,
            default_entity_id: format!(
                "{}.rustkvm_{}_{}",
                entity.component, self.device_id, entity.id
            ),
            enabled_by_default: entity.disabled.then_some(false),
            json_attributes_topic: if entity.attributes.is_empty() {
                None
            } else {
                topic(entity.state)
            },
            json_attributes_template: entity.attributes,
            options: is("select").then_some(options),
            release_url: entity.release_url,
        };
        self.publish_json(&self.discovery_topic(entity), &payload, true).await;
    }

    async fn publish_control(&self, control: &Control, device: &HaDevice, options: &[String]) {
        let (shown, hidden) = if self.enable_actions {
            (Some(&control.active), control.read_only.as_ref())
        } else {
            (control.read_only.as_ref(), Some(&control.active))
        };
        if let Some(entity) = hidden {
            self.remove_entity(entity).await;
        }
        if let Some(entity) = shown {
            self.publish_entity(entity, device, options).await;
        }
    }

    /// An empty retained message deletes the entity from Home Assistant.
    async fn remove_entity(&self, entity: &Entity) {
        self.publish_string(&self.discovery_topic(entity), true, "").await;
    }

    async fn remove_control(&self, control: &Control) {
        self.remove_entity(&control.active).await;
        if let Some(entity) = &control.read_only {
            self.remove_entity(entity).await;
        }
    }

    async fn remove_atx_discovery(&self) {
        for entity in ATX_LEDS {
            self.remove_entity(entity).await;
        }
        for control in ATX_BUTTONS {
            self.remove_control(control).await;
        }
    }

    async fn remove_dc_discovery(&self) {
        for entity in DC_METERS {
            self.remove_entity(entity).await;
        }
        self.remove_control(&DC_POWER).await;
        self.remove_control(&DC_RESTORE).await;
    }

    pub async fn remove_all_discovery(&self) {
        for entity in STATUS {
            self.remove_entity(entity).await;
        }
        for control in [&VIRTUAL_MEDIA, &JIGGLER, &REBOOT] {
            self.remove_control(control).await;
        }
        self.remove_entity(&FIRMWARE).await;
        self.remove_atx_discovery().await;
        self.remove_dc_discovery().await;

        info!("removed all HA discovery entries");
    }

    pub async fn cleanup_all_topics(&self) {
        self.remove_all_discovery().await;

        for topic in [
            "status",
            "video/state",
            "cloud/state",
            "sessions/state",
            "usb/state",
            "jiggler/state",
            "network/state",
            "system/state",
            "virtual_media/state",
            "update/state",
            "atx/state",
            "dc/state",
        ] {
            self.publish_string(&self.topic(topic), true, "").await;
        }

        info!("cleaned up all MQTT topics and discovery entries");
    }

    pub async fn publish_ha_discovery(&self) {
        let device = self.ha_device();

        for entity in STATUS {
            self.publish_entity(entity, &device, &[]).await;
        }
        self.publish_control(&VIRTUAL_MEDIA, &device, &get_available_images().await).await;
        self.publish_control(&JIGGLER, &device, &[]).await;
        self.publish_control(&REBOOT, &device, &[]).await;
        self.publish_entity(&FIRMWARE, &device, &[]).await;

        let extension = get_active_extension().await;
        match extension.as_str() {
            "atx-power" => {
                for entity in ATX_LEDS {
                    self.publish_entity(entity, &device, &[]).await;
                }
                for control in ATX_BUTTONS {
                    self.publish_control(control, &device, &[]).await;
                }
                self.remove_dc_discovery().await;
            }
            "dc-power" => {
                for entity in DC_METERS {
                    self.publish_entity(entity, &device, &[]).await;
                }
                self.publish_control(&DC_POWER, &device, &[]).await;
                if get_dc_state().restore_state >= 0 {
                    let options = ["off", "on", "last_state"].map(String::from);
                    self.publish_control(&DC_RESTORE, &device, &options).await;
                } else {
                    self.remove_control(&DC_RESTORE).await;
                }
                self.remove_atx_discovery().await;
            }
            _ => {
                self.remove_atx_discovery().await;
                self.remove_dc_discovery().await;
            }
        }

        info!(%extension, "published Home Assistant discovery configs");
    }

    /// The image list is part of the discovery message, so a changed list needs a new one.
    pub(super) async fn publish_virtual_media_options(&self, options: &[String]) {
        self.publish_entity(&VIRTUAL_MEDIA.active, &self.ha_device(), options).await;
    }
}
