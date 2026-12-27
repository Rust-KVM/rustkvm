use std::time::Duration;

use mdns_sd::{DaemonEvent, IfKind, ServiceDaemon, ServiceInfo};
use tracing::{debug, info, warn};

use crate::error::Result;

const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(500);

/// Announces the web UI as `<hostname>.local` on every network port.
///
/// Addresses follow the interfaces: a cable plugged in later or a new DHCP
/// lease is picked up by the daemon without a restart.
pub struct Mdns {
    daemon: ServiceDaemon,
}

impl Mdns {
    pub fn start(hostname: &str, http_port: u16, https_port: u16) -> Result<Self> {
        let daemon = ServiceDaemon::new()?;
        // The web server listens on IPv4 only. Announcing IPv6 addresses would
        // send browsers to a port that refuses the connection.
        daemon.disable_interface(vec![IfKind::IPv6, IfKind::LoopbackV4])?;

        let events = daemon.monitor()?;
        std::thread::Builder::new().name("mdns-events".to_string()).spawn(move || {
            while let Ok(event) = events.recv() {
                log_event(event);
            }
        })?;

        for (service_type, port) in
            [("_http._tcp.local.", http_port), ("_https._tcp.local.", https_port)]
        {
            let service = ServiceInfo::new(
                service_type,
                hostname,
                &format!("{hostname}.local."),
                (),
                port,
                None,
            )?
            .enable_addr_auto();
            daemon.register(service)?;
        }

        info!("announcing http(s)://{hostname}.local/ over mDNS");
        Ok(Self { daemon })
    }

    /// Withdraws the announcement, so clients drop the cached address. Waits
    /// for the daemon: the process exits right after this.
    pub fn stop(&self) -> Result<()> {
        let done = self.daemon.shutdown()?;
        let _ = done.recv_timeout(SHUTDOWN_TIMEOUT);
        Ok(())
    }
}

fn log_event(event: DaemonEvent) {
    match event {
        DaemonEvent::NameChange(change) => warn!(
            interface = change.intf_name,
            "mDNS name {} is taken on this network, using {}", change.original, change.new_name
        ),
        DaemonEvent::Error(e) => warn!("mDNS error: {e}"),
        other => debug!("mDNS: {other:?}"),
    }
}
