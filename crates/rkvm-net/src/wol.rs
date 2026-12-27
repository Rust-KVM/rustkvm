use std::str::FromStr;

use macaddr::MacAddr6;
use tokio::net::UdpSocket;
use tracing::{info, warn};

use crate::error::{Error, Result};
use crate::ports;

const LIMITED_BROADCAST: &str = "255.255.255.255";
const WOL_PORT: u16 = 9;

pub async fn send_magic_packet(mac_address: &str, broadcast_ip: Option<&str>) -> Result<()> {
    let mac = MacAddr6::from_str(mac_address)
        .map_err(|e| Error::InvalidMac { mac: mac_address.to_string(), reason: e.to_string() })?;

    let mut packet: Vec<u8> = Vec::with_capacity(6 + 16 * 6);
    packet.extend_from_slice(&[0xFF; 6]);
    for _ in 0..16 {
        packet.extend_from_slice(mac.as_bytes());
    }

    // An explicit address is routed as usual.
    if let Some(target) = broadcast_ip {
        send(&packet, target, None).await?;
        info!(mac = mac_address, target, "WOL magic packet sent");
        return Ok(());
    }

    // The kernel sends a broadcast out of the default route's port only, so a
    // computer behind the other port would never see it.
    let mut sent_on = Vec::new();
    for port in ports::ports().into_iter().filter(|p| p.link_up) {
        match send(&packet, LIMITED_BROADCAST, Some(&port.name)).await {
            Ok(()) => sent_on.push(port.name),
            Err(e) => warn!(port = port.name, "WOL magic packet not sent: {e}"),
        }
    }
    if sent_on.is_empty() {
        send(&packet, LIMITED_BROADCAST, None).await?;
    }
    info!(mac = mac_address, ports = ?sent_on, "WOL magic packet broadcast");
    Ok(())
}

async fn send(packet: &[u8], target: &str, port: Option<&str>) -> Result<()> {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).await?;
    socket.set_broadcast(true)?;
    if let Some(name) = port {
        socket.bind_device(Some(name.as_bytes()))?;
    }
    socket.send_to(packet, (target, WOL_PORT)).await?;
    Ok(())
}
