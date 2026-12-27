use std::sync::Arc;

use anyhow::{Result, bail};
use bcrypt::{DEFAULT_COST, hash, verify};
use tokio::sync::{Mutex, RwLock};
use tracing::{info, warn};

use crate::config::api_token::{self, ApiTokenState};
use crate::config::persistence::ConfigPersistence;
use crate::config::types::Config;

#[derive(Debug)]
pub struct ConfigManager {
    config: Arc<RwLock<Config>>,
    persistence: ConfigPersistence,
    /// Held for a whole read-change-save cycle: two saves at once would write
    /// the same temp file.
    writer: Arc<Mutex<()>>,
}

impl ConfigManager {
    pub fn new() -> Self {
        Self::with_persistence(ConfigPersistence::new())
    }

    pub fn with_persistence(persistence: ConfigPersistence) -> Self {
        Self {
            config: Arc::new(RwLock::new(Config::default())),
            persistence,
            writer: Arc::new(Mutex::new(())),
        }
    }

    pub async fn load(&self) -> Result<()> {
        let loaded_config = self.persistence.load().await?;
        *self.config.write().await = loaded_config;
        info!("Configuration loaded successfully");
        Ok(())
    }

    pub async fn save(&self) -> Result<()> {
        let _writer = self.writer.lock().await;
        let config = self.config.read().await;
        self.persistence.save(&config).await?;
        info!("Configuration saved successfully");
        Ok(())
    }

    pub async fn get(&self) -> Config {
        self.config.read().await.clone()
    }

    /// Applies `updater` to a copy, then validates and saves it. The running
    /// configuration changes only when both succeed, so a rejected value can
    /// neither take effect nor make every later save fail.
    pub async fn update<F>(&self, updater: F) -> Result<()>
    where
        F: FnOnce(&mut Config),
    {
        let writer = self.writer.clone().lock_owned().await;
        let mut next = self.get().await;
        updater(&mut next);

        if let Err(errors) = next.validate() {
            warn!("Configuration validation failed: {:?}", errors);
            bail!("Configuration validation failed: {:?}", errors);
        }

        // In a task of its own: a browser that disconnects drops its request at
        // any await, and the file must not change without the running config.
        let (config, persistence) = (self.config.clone(), self.persistence.clone());
        tokio::spawn(async move {
            let _writer = writer;
            persistence.save(&next).await?;
            *config.write().await = next;
            Ok(())
        })
        .await?
    }

    /// Goes from auth mode `from` to `to` with the given password hash, in one
    /// save. Returns false, changing nothing, when the device is no longer in
    /// mode `from` (another request got there first).
    pub async fn switch_auth_mode(
        &self,
        from: &str,
        to: &str,
        hashed_password: Option<String>,
    ) -> Result<bool> {
        let mut switched = false;
        self.update(|config| {
            if config.local_auth_mode == from {
                config.local_auth_mode = to.to_string();
                config.hashed_password = hashed_password;
                switched = true;
            }
        })
        .await?;
        Ok(switched)
    }

    /// Defaults for everything except what decides who can reach the device
    /// and how: the password, the API token, HTTPS, the cloud registration and
    /// the network settings.
    pub async fn reset_settings(&self) -> Result<()> {
        self.update(|config| {
            let old = std::mem::take(config);
            config.device_id = old.device_id;
            config.local_auth_mode = old.local_auth_mode;
            config.hashed_password = old.hashed_password;
            config.api_token_sha256 = old.api_token_sha256;
            config.api_token_created_at = old.api_token_created_at;
            config.tls_mode = old.tls_mode;
            config.cloud_url = old.cloud_url;
            config.cloud_app_url = old.cloud_app_url;
            config.cloud_token = old.cloud_token;
            config.google_identity = old.google_identity;
            config.local_loopback_only = old.local_loopback_only;
            config.network_config = old.network_config;
        })
        .await
    }

    /// Back to an unconfigured device, in memory too: a save after this must
    /// not bring the old password back.
    pub async fn factory_reset(&self) -> Result<()> {
        self.update(|config| *config = Config::default()).await
    }

    pub async fn set_cloud_config(
        &self,
        cloud_url: Option<String>,
        cloud_token: Option<String>,
    ) -> Result<()> {
        self.update(|config| {
            if let Some(url) = cloud_url {
                config.cloud_url = url;
            }
            config.cloud_token = cloud_token;
        })
        .await
    }

    pub async fn is_setup(&self) -> bool {
        let config = self.get().await;
        !config.is_setup_required()
    }

    /// Reads the configuration in place. Prefer this to [`Self::get`] on
    /// request paths: `get` clones every string in the configuration.
    pub async fn read<R>(&self, f: impl FnOnce(&Config) -> R) -> R {
        f(&*self.config.read().await)
    }

    pub async fn create_api_token(&self) -> Result<String> {
        let token = api_token::generate_token();
        let digest = api_token::hash_token(&token);
        let created_at = chrono::Utc::now().to_rfc3339();
        self.update(|config| {
            config.api_token_sha256 = Some(digest);
            config.api_token_created_at = Some(created_at);
        })
        .await?;
        Ok(token)
    }

    pub async fn revoke_api_token(&self) -> Result<()> {
        self.update(|config| {
            config.api_token_sha256 = None;
            config.api_token_created_at = None;
        })
        .await
    }

    pub async fn api_token_state(&self) -> ApiTokenState {
        let config = self.config.read().await;
        ApiTokenState {
            enabled: config.api_token_sha256.is_some(),
            created_at: config.api_token_created_at.clone(),
        }
    }

    pub async fn validate_api_token(&self, token: &str) -> bool {
        let config = self.config.read().await;
        config
            .api_token_sha256
            .as_deref()
            .is_some_and(|stored| api_token::verify_token(token, stored))
    }

    pub async fn validate_password(&self, password: &str) -> bool {
        let config = self.get().await;

        if let Some(ref hashed_password) = config.hashed_password {
            let password = password.to_string();
            let hashed_password = hashed_password.clone();

            match tokio::task::spawn_blocking(move || verify(password, &hashed_password)).await {
                Ok(Ok(is_valid)) => is_valid,
                Ok(Err(e)) => {
                    warn!("Password verification failed: {}", e);
                    false
                }
                Err(e) => {
                    warn!("Task join error during password verification: {}", e);
                    false
                }
            }
        } else {
            false
        }
    }

    pub async fn hash_password(&self, password: &str) -> Result<String> {
        let password = password.to_string();

        let hashed = tokio::task::spawn_blocking(move || hash(password, DEFAULT_COST)).await??;

        Ok(hashed)
    }

    pub fn config_path(&self) -> &std::path::Path {
        self.persistence.path()
    }

    pub fn config_exists(&self) -> bool {
        self.persistence.exists()
    }
}

impl Default for ConfigManager {
    fn default() -> Self {
        Self::new()
    }
}
