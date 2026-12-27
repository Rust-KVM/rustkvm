use serde::{Deserialize, Serialize};

/// One physical network port of the device, as reported by `getNetworkState`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkPort {
    /// Interface name, e.g. `eth0`.
    pub name: String,
    pub mac: String,
    /// Whether a cable with a live peer is plugged in.
    pub link_up: bool,
    pub ips: Vec<String>,
}
