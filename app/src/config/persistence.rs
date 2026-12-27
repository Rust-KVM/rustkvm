use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tracing::{debug, error, info, trace, warn};

use crate::config::types::Config;

const DEFAULT_CONFIG_PATH: &str = "/userdata/rustkvm/config.toml";

/// Top-level keys that older builds wrote and `Config` no longer has: the AI experiment
/// (`ai_enabled`, `ai_model`, ...) and the device LCD settings (`display_rotation`,
/// `display_max_brightness`, ...; RustKVM boards have no LCD). Matching keys are dropped
/// with a warning on load so the strict `deny_unknown_fields` check still rejects typos.
const DEPRECATED_KEY_PREFIXES: &[&str] = &["ai_", "display_"];

pub(crate) async fn write_atomic_secret(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .await
            .with_context(|| format!("Failed to create directory: {parent:?}"))?;
    }

    let temp_path = path.with_extension("tmp");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp_path)
        .await
        .with_context(|| format!("Failed to create temp file: {temp_path:?}"))?;
    file.write_all(contents)
        .await
        .with_context(|| format!("Failed to write temp file: {temp_path:?}"))?;
    // tokio reports a failed write on flush, not on sync_all: without this a full
    // disk went unnoticed and the empty temp file replaced the good one.
    file.flush().await.with_context(|| format!("Failed to write temp file: {temp_path:?}"))?;
    file.sync_all().await.with_context(|| format!("Failed to fsync temp file: {temp_path:?}"))?;
    drop(file);

    fs::rename(&temp_path, path)
        .await
        .with_context(|| format!("Failed to rename {temp_path:?} -> {path:?}"))?;

    if let Some(parent) = path.parent()
        && let Ok(dir) = fs::File::open(parent).await
    {
        let _ = dir.sync_all().await;
    }
    Ok(())
}

fn parse(contents: &[u8], path: &Path) -> Result<Config> {
    let contents = std::str::from_utf8(contents).context("the file is not text")?;
    if contents.trim().is_empty() {
        bail!("the file is empty");
    }

    let mut table = toml::from_str::<toml::Table>(contents)
        .with_context(|| "Failed to parse TOML configuration")?;
    let deprecated: Vec<String> = table
        .keys()
        .filter(|k| DEPRECATED_KEY_PREFIXES.iter().any(|p| k.starts_with(p)))
        .cloned()
        .collect();
    for key in deprecated {
        table.remove(&key);
        warn!(
            "Ignoring deprecated config key `{key}` in {path:?}; it will be dropped on next save"
        );
    }
    let mut config =
        table.try_into::<Config>().with_context(|| "Failed to parse TOML configuration")?;

    if let Err(errors) = config.validate() {
        bail!("Configuration validation failed for {path:?}: {errors:?}");
    }
    Ok(config)
}

#[derive(Debug, Clone)]
pub struct ConfigPersistence {
    config_path: PathBuf,
}

impl ConfigPersistence {
    pub fn new() -> Self {
        Self { config_path: PathBuf::from(DEFAULT_CONFIG_PATH) }
    }

    pub fn with_path<P: AsRef<Path>>(path: P) -> Self {
        Self { config_path: path.as_ref().to_path_buf() }
    }

    /// Loads the configuration, or the last good copy of it when the file is
    /// damaged (cut-off write, file system error, typo in a manual edit). Without
    /// a copy that is an error: the defaults have no password, so starting with
    /// them would let anyone on the network claim the device.
    pub async fn load(&self) -> Result<Config> {
        trace!("Loading configuration from {:?}", self.config_path);

        let backup_path = self.backup_path();
        let backup = fs::read(&backup_path).await.ok();
        let contents = match fs::read(&self.config_path).await {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                debug!("Configuration file doesn't exist, using defaults");
                return Ok(Config::default());
            }
            Ok(contents) if contents.trim_ascii().is_empty() && backup.is_none() => {
                debug!("Configuration file is empty, using defaults");
                return Ok(Config::default());
            }
            contents => contents
                .with_context(|| format!("Failed to read config file: {:?}", self.config_path)),
        };

        match contents.and_then(|c| Ok((parse(&c, &self.config_path)?, c))) {
            Ok((config, contents)) => {
                if backup.as_ref() != Some(&contents) {
                    self.write_backup(&contents).await;
                }
                info!("Configuration loaded from {:?}", self.config_path);
                Ok(config)
            }
            Err(e) => {
                let Some(config) = backup.and_then(|b| parse(&b, &backup_path).ok()) else {
                    return Err(e);
                };
                error!(
                    "{:?} is damaged, using the last good copy {backup_path:?}. The next saved \
                     setting replaces the damaged file. {e:#}",
                    self.config_path
                );
                Ok(config)
            }
        }
    }

    fn backup_path(&self) -> PathBuf {
        self.config_path.with_extension("toml.bak")
    }

    async fn write_backup(&self, contents: &[u8]) {
        if let Err(e) = write_atomic_secret(&self.backup_path(), contents).await {
            warn!("No backup of the configuration: {e:#}");
        }
    }

    pub async fn save(&self, config: &Config) -> Result<()> {
        trace!("Saving configuration to {:?}", self.config_path);

        let toml_content = toml::to_string_pretty(config)
            .with_context(|| "Failed to serialize configuration to TOML")?;

        write_atomic_secret(&self.config_path, toml_content.as_bytes()).await?;
        self.write_backup(toml_content.as_bytes()).await;

        info!("Configuration saved to {:?}", self.config_path);
        Ok(())
    }

    pub fn exists(&self) -> bool {
        self.config_path.exists()
    }

    pub fn path(&self) -> &Path {
        &self.config_path
    }
}

impl Default for ConfigPersistence {
    fn default() -> Self {
        Self::new()
    }
}
