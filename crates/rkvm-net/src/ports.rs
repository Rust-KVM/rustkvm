use std::net::Ipv4Addr;
use std::path::Path;

use if_addrs::{IfAddr, Interface};

const SYS_CLASS_NET: &str = "/sys/class/net";

/// A physical network port of the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub name: String,
    pub mac: String,
    /// Whether a cable with a live peer is plugged in.
    pub link_up: bool,
    pub ipv4: Vec<Ipv4Addr>,
}

/// The physical network ports in name order, with or without a cable.
pub fn ports() -> Vec<Port> {
    ports_in(Path::new(SYS_CLASS_NET), &if_addrs::get_if_addrs().unwrap_or_default())
}

pub fn ports_in(sys_class_net: &Path, addrs: &[Interface]) -> Vec<Port> {
    let Ok(entries) = std::fs::read_dir(sys_class_net) else { return Vec::new() };
    let mut ports: Vec<Port> = entries
        .flatten()
        // Bridges, tunnels and loopback have no backing hardware device.
        .filter(|entry| entry.path().join("device").exists())
        .map(|entry| {
            let read = |file: &str| {
                std::fs::read_to_string(entry.path().join(file))
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            Port {
                mac: read("address"),
                link_up: read("operstate") == "up",
                ipv4: addrs.iter().filter(|i| i.name == name).filter_map(ipv4_of).collect(),
                name,
            }
        })
        .collect();
    ports.sort_by(|a, b| a.name.cmp(&b.name));
    ports
}

/// Every IPv4 address the device can be reached at, VPN interfaces included.
pub fn ipv4_addresses() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .iter()
        .filter(|iface| !iface.is_loopback())
        .filter_map(ipv4_of)
        .collect()
}

fn ipv4_of(iface: &Interface) -> Option<Ipv4Addr> {
    match &iface.addr {
        IfAddr::V4(v4) => Some(v4.ip),
        IfAddr::V6(_) => None,
    }
}
