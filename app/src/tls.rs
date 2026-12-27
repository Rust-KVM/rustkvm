use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, TimeDelta, Utc};
use futures_util::stream::{BoxStream, StreamExt};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::sign::CertifiedKey;
use salvo::conn::rustls::{Keycert, RustlsConfig};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, watch};
use tracing::{info, warn};
use x509_parser::extensions::GeneralName;

use crate::config::get_config_manager;
use crate::config::persistence::write_atomic_secret;

/// On the userdata partition: a browser exception or an installed certificate
/// stays valid across restarts and firmware updates.
pub const CERT_DIR: &str = "/userdata/rustkvm/tls";

/// Apple systems reject server certificates valid for more than 825 days,
/// even ones the user has installed as trusted.
const VALIDITY: TimeDelta = TimeDelta::days(824);
const RENEW_BEFORE_EXPIRY: TimeDelta = TimeDelta::days(30);
const RENEW_CHECK_PERIOD: std::time::Duration = std::time::Duration::from_secs(60);

pub async fn init() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(())
}

/// A certificate chain followed by its private key, in one PEM text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pem: String,
}

impl Identity {
    /// Fails unless `pem` holds a certificate and the private key belonging to it.
    pub fn from_pem(pem: String) -> Result<Self> {
        let chain = CertificateDer::pem_slice_iter(pem.as_bytes())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| anyhow!("the certificate is not valid PEM: {e}"))?;
        if chain.is_empty() {
            bail!("no certificate found in the PEM text");
        }
        let key = PrivateKeyDer::from_pem_slice(pem.as_bytes())
            .map_err(|e| anyhow!("the private key is not valid PEM: {e}"))?;
        CertifiedKey::from_der(chain, key, &rustls::crypto::ring::default_provider()).map_err(
            |e| match e {
                rustls::Error::InconsistentKeys(_) => {
                    anyhow!("the private key does not belong to this certificate")
                }
                e => anyhow!("the certificate or private key cannot be used: {e}"),
            },
        )?;
        Ok(Self { pem })
    }

    pub fn self_signed(names: &[String], now: DateTime<Utc>) -> Result<Self> {
        let timestamp = |t: DateTime<Utc>| time::OffsetDateTime::from_unix_timestamp(t.timestamp());
        let mut params = rcgen::CertificateParams::new(names.to_vec())?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(rcgen::DnType::CommonName, "RustKVM");
        // A day of slack for browsers whose clock is behind.
        params.not_before = timestamp(now - TimeDelta::days(1))?;
        params.not_after = timestamp(now - TimeDelta::days(1) + VALIDITY)?;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        let key = rcgen::KeyPair::generate()?;
        let cert = params.self_signed(&key)?;
        Ok(Self { pem: format!("{}{}", cert.pem(), key.serialize_pem()) })
    }

    /// Whether a new self-signed certificate is needed: an address or name is
    /// missing, or it expires soon. "Not valid yet" does not count: without a
    /// battery-backed clock the device starts in the past until NTP answers.
    pub fn needs_renewal(&self, names: &[String], now: DateTime<Utc>) -> bool {
        match self.names_and_expiry() {
            Ok((covered, expiry)) => {
                expiry < now + RENEW_BEFORE_EXPIRY || names.iter().any(|n| !covered.contains(n))
            }
            Err(e) => {
                warn!("cannot read the stored certificate: {e}");
                true
            }
        }
    }

    fn names_and_expiry(&self) -> Result<(Vec<String>, DateTime<Utc>)> {
        let der = CertificateDer::from_pem_slice(self.pem.as_bytes())
            .map_err(|e| anyhow!("not a PEM certificate: {e}"))?;
        let (_, cert) = x509_parser::parse_x509_certificate(&der)?;
        let names = cert
            .subject_alternative_name()?
            .map(|san| san.value.general_names.iter().filter_map(name_text).collect())
            .unwrap_or_default();
        let expiry = DateTime::from_timestamp(cert.validity().not_after.timestamp(), 0)
            .context("expiry date out of range")?;
        Ok((names, expiry))
    }

    fn server_config(&self) -> RustlsConfig {
        RustlsConfig::new(Keycert::new().cert(self.pem.as_str()).key(self.pem.as_str()))
    }
}

fn name_text(name: &GeneralName<'_>) -> Option<String> {
    match name {
        GeneralName::DNSName(name) => Some(name.to_string()),
        GeneralName::IPAddress(octets) => {
            <[u8; 4]>::try_from(*octets).ok().map(|v4| std::net::Ipv4Addr::from(v4).to_string())
        }
        _ => None,
    }
}

/// The certificate files of the device.
#[derive(Debug, Clone)]
pub struct IdentityStore {
    dir: PathBuf,
}

impl IdentityStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The stored self-signed certificate, replaced when it needs renewal.
    pub async fn self_signed(&self, names: &[String], now: DateTime<Utc>) -> Result<Identity> {
        let path = self.dir.join("self-signed.pem");
        if let Ok(identity) = load(&path).await
            && !identity.needs_renewal(names, now)
        {
            return Ok(identity);
        }
        let identity = Identity::self_signed(names, now)?;
        // HTTPS still works from memory, it only asks for a new browser
        // exception after the next restart.
        if let Err(e) = write_atomic_secret(&path, identity.pem.as_bytes()).await {
            warn!("self-signed certificate not saved: {e:#}");
        }
        info!(?names, "generated a self-signed certificate");
        Ok(identity)
    }

    pub async fn custom(&self) -> Result<Identity> {
        load(&self.custom_path()).await
    }

    pub async fn save_custom(&self, identity: &Identity) -> Result<()> {
        write_atomic_secret(&self.custom_path(), identity.pem.as_bytes()).await
    }

    pub async fn remove_custom(&self) -> Result<()> {
        match tokio::fs::remove_file(self.custom_path()).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    fn custom_path(&self) -> PathBuf {
        self.dir.join("custom.pem")
    }
}

async fn load(path: &Path) -> Result<Identity> {
    let pem = tokio::fs::read_to_string(path)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    Identity::from_pem(pem)
}

/// The certificate the HTTPS listener serves; sending a new one reloads it.
struct Server {
    store: IdentityStore,
    hostname: String,
    active: watch::Sender<Identity>,
    /// Whether the active certificate is the user's own.
    custom: Mutex<bool>,
}

static SERVER: OnceLock<Server> = OnceLock::new();

impl Server {
    /// Names and addresses a browser may use for this device right now.
    fn names(&self) -> Vec<String> {
        names_for(&self.hostname)
    }
}

fn names_for(hostname: &str) -> Vec<String> {
    let mut names = vec!["localhost".to_string(), "127.0.0.1".to_string()];
    names.extend([hostname.to_string(), format!("{hostname}.local")]);
    names.extend(rkvm_net::ports::ipv4_addresses().iter().map(ToString::to_string));
    names
}

/// Loads or creates the certificate and returns the configurations for the
/// HTTPS listener: the current one, then one per change.
pub async fn serve(hostname: &str) -> Result<BoxStream<'static, RustlsConfig>> {
    let store = IdentityStore::new(CERT_DIR);
    let wants_custom = get_config_manager().read(|cfg| cfg.tls_mode == "custom").await;
    let custom = if wants_custom {
        store
            .custom()
            .await
            .inspect_err(|e| warn!("custom certificate not usable, using a self-signed one: {e:#}"))
            .ok()
    } else {
        None
    };
    let is_custom = custom.is_some();
    let identity = match custom {
        Some(identity) => identity,
        None => store.self_signed(&names_for(hostname), Utc::now()).await?,
    };

    let (active, mut changes) = watch::channel(identity);
    changes.mark_changed();
    SERVER
        .set(Server {
            store,
            hostname: hostname.to_string(),
            active,
            custom: Mutex::new(is_custom),
        })
        .map_err(|_| anyhow!("HTTPS is already set up"))?;
    tokio::spawn(renew_periodically());

    Ok(futures_util::stream::unfold(changes, |mut changes| async move {
        changes.changed().await.ok()?;
        let config = changes.borrow_and_update().server_config();
        Some((config, changes))
    })
    .boxed())
}

/// Keeps the self-signed certificate matching the device: the first boot may
/// start before DHCP answers, and an address can change later.
async fn renew_periodically() {
    let Some(server) = SERVER.get() else { return };
    let mut tick = tokio::time::interval(RENEW_CHECK_PERIOD);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let custom = server.custom.lock().await;
        let (names, now) = (server.names(), Utc::now());
        if *custom || !server.active.borrow().needs_renewal(&names, now) {
            continue;
        }
        match server.store.self_signed(&names, now).await {
            Ok(identity) => {
                server.active.send_replace(identity);
            }
            Err(e) => warn!("self-signed certificate not renewed: {e:#}"),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct TlsState {
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certificate: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "privateKey")]
    pub private_key: Option<String>,
}

pub async fn get_tls_state() -> Result<TlsState> {
    let custom = match SERVER.get() {
        Some(server) => *server.custom.lock().await,
        None => false,
    };
    let mode = if custom { "custom" } else { "self-signed" };
    Ok(TlsState { mode: mode.to_string(), certificate: None, private_key: None })
}

/// Switches the certificate; new connections get it right away.
pub async fn apply_tls_state(
    mode: &str,
    certificate_pem: Option<&str>,
    private_key_pem: Option<&str>,
) -> Result<()> {
    let server = SERVER.get().context("HTTPS is not running")?;
    let mut custom = server.custom.lock().await;
    let identity = match mode {
        "custom" => {
            let certificate = certificate_pem.unwrap_or_default().trim();
            let private_key = private_key_pem.unwrap_or_default().trim();
            if certificate.is_empty() || private_key.is_empty() {
                bail!("certificate and privateKey are required for custom mode");
            }
            let identity = Identity::from_pem(format!("{certificate}\n{private_key}\n"))?;
            server.store.save_custom(&identity).await?;
            identity
        }
        "self-signed" => {
            let identity = server.store.self_signed(&server.names(), Utc::now()).await?;
            server.store.remove_custom().await?;
            identity
        }
        other => bail!("invalid TLS mode: {other}"),
    };

    let mode = mode.to_string();
    info!(mode, "HTTPS certificate changed");
    let is_custom = mode == "custom";
    get_config_manager().update(move |cfg| cfg.tls_mode = mode).await?;
    server.active.send_replace(identity);
    *custom = is_custom;
    Ok(())
}
