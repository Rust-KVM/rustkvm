use std::net::IpAddr;
use std::time::{Duration, Instant};

use rustkvm::cloud::WebRTCSessionRequest;
use rustkvm::config::ConfigManager;
use rustkvm::config::persistence::ConfigPersistence;
use rustkvm::dev_mode::validate_ssh_keys;
use rustkvm::web::ratelimit::{RateLimiter, attempt_source};
use rustkvm::web::sessions::LoginSessions;

const MINUTE: u64 = 60;

fn ip(s: &str) -> IpAddr {
    s.parse().expect("ip")
}

fn manager(dir: &tempfile::TempDir) -> ConfigManager {
    ConfigManager::with_persistence(ConfigPersistence::with_path(dir.path().join("config.toml")))
}

#[test]
fn only_a_local_proxy_can_name_the_client() {
    assert_eq!(attempt_source(Some(ip("192.168.1.9")), Some("1.2.3.4")), ip("192.168.1.9"));
    assert_eq!(
        attempt_source(Some(ip("127.0.0.1")), Some("6.6.6.6, 100.64.0.7")),
        ip("100.64.0.7")
    );
    assert_eq!(attempt_source(Some(ip("127.0.0.1")), Some("garbage")), ip("127.0.0.1"));
    assert_eq!(attempt_source(Some(ip("127.0.0.1")), None), ip("127.0.0.1"));
}

#[test]
fn attempts_are_counted_before_the_result_is_known() {
    let limiter = RateLimiter::new();
    let now = Instant::now();
    let allowed = (0..30).filter(|_| limiter.begin_attempt(ip("10.0.0.1"), now).is_ok()).count();
    assert_eq!(allowed, 5);
    assert!(limiter.begin_attempt(ip("10.0.0.2"), now).is_ok(), "other addresses are not affected");
}

#[test]
fn success_clears_the_count() {
    let limiter = RateLimiter::new();
    let now = Instant::now();
    for _ in 0..20 {
        assert!(limiter.begin_attempt(ip("10.0.0.1"), now).is_ok());
        limiter.record_success(ip("10.0.0.1"));
    }
}

#[test]
fn waiting_out_each_lock_makes_the_next_one_longer() {
    let limiter = RateLimiter::new();
    let source = ip("10.0.0.1");
    let mut now = Instant::now();
    for lock_minutes in [15, 30, 60, 120, 120] {
        for _ in 0..5 {
            assert!(limiter.begin_attempt(source, now).is_ok());
        }
        let wait = limiter.begin_attempt(source, now).expect_err("locked");
        assert_eq!(wait, lock_minutes * MINUTE + 1);
        now += Duration::from_secs(wait);
    }
    now += Duration::from_secs(5 * 60 * MINUTE);
    for _ in 0..5 {
        assert!(limiter.begin_attempt(source, now).is_ok());
    }
    assert_eq!(limiter.begin_attempt(source, now), Err(15 * MINUTE + 1), "forgotten when quiet");
}

#[tokio::test]
async fn logins_are_separate_expire_and_survive_a_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("sessions.json");
    let sessions = LoginSessions::load(&path);
    let phone = sessions.create(1_000).await;
    let laptop = sessions.create(1_000).await;

    let stored = std::fs::read_to_string(&path).expect("read back");
    assert!(!stored.contains(&phone), "the token itself must not be on disk");

    let sessions = LoginSessions::load(&path);
    let phone_id = sessions.find(&phone, 2_000).await.expect("phone is logged in");
    assert!(sessions.find("", 2_000).await.is_none());

    sessions.remove(&phone_id).await.expect("log out");
    assert!(sessions.find(&phone, 2_000).await.is_none());
    assert!(sessions.find(&laptop, 2_000).await.is_some(), "other logins stay");

    let week = 7 * 24 * 60 * MINUTE as i64;
    assert!(sessions.find(&laptop, 1_000 + week).await.is_none(), "expired");

    std::fs::write(&path, "{damaged").expect("write");
    assert!(LoginSessions::load(&path).find(&laptop, 2_000).await.is_none());
}

#[tokio::test]
async fn number_of_logins_is_bounded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let sessions = LoginSessions::load(dir.path().join("sessions.json"));
    let first = sessions.create(0).await;
    let mut last = String::new();
    for now in 1..=32 {
        last = sessions.create(now).await;
    }
    assert!(sessions.find(&first, 40).await.is_none());
    assert!(sessions.find(&last, 40).await.is_some());
}

#[tokio::test]
async fn rejected_update_changes_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = manager(&dir);
    let bad = config.update(|c| c.usb_config.vendor_id = "nonsense".to_string()).await;
    assert!(bad.is_err());
    assert_eq!(config.get().await.usb_config.vendor_id, "0x1d6b");
    config.update(|c| c.jiggler_enabled = true).await.expect("later saves still work");
}

#[tokio::test]
async fn concurrent_updates_are_all_saved() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = std::sync::Arc::new(manager(&dir));
    let tasks: Vec<_> = (0..20)
        .map(|_| {
            let config = config.clone();
            tokio::spawn(async move {
                config.update(|c| c.network_config.lldp_tx_tlvs.push("x".to_string())).await
            })
        })
        .collect();
    for task in tasks {
        task.await.expect("join").expect("update");
    }
    let reloaded = manager(&dir);
    reloaded.load().await.expect("load");
    assert_eq!(
        reloaded.get().await.network_config.lldp_tx_tlvs,
        config.get().await.network_config.lldp_tx_tlvs
    );
    assert_eq!(reloaded.get().await.network_config.lldp_tx_tlvs.len(), 24);
}

#[tokio::test]
async fn auth_mode_switches_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = manager(&dir);
    let hash = config.hash_password("correct horse").await.expect("hash");
    assert!(config.switch_auth_mode("", "password", Some(hash)).await.expect("save"));
    assert!(!config.switch_auth_mode("", "noPassword", None).await.expect("save"));
    assert!(config.validate_password("correct horse").await);
    assert!(!config.validate_password("wrong horse").await);
}

#[tokio::test]
async fn reset_settings_keeps_access_and_network() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = manager(&dir);
    let token = config.create_api_token().await.expect("token");
    config
        .update(|c| {
            c.local_auth_mode = "password".to_string();
            c.hashed_password = Some("hash".to_string());
            c.local_loopback_only = true;
            c.network_config.ipv4_mode = "static".to_string();
            c.tls_mode = "self-signed".to_string();
            c.cloud_token = Some("cloud".to_string());
            c.google_identity = Some("aud:owner".to_string());
            c.jiggler_enabled = true;
        })
        .await
        .expect("update");

    config.reset_settings().await.expect("reset");
    let after = config.get().await;
    assert!(!after.jiggler_enabled);
    assert_eq!(after.local_auth_mode, "password");
    assert_eq!(after.hashed_password.as_deref(), Some("hash"));
    assert_eq!(after.network_config.ipv4_mode, "static");
    assert!(after.local_loopback_only);
    assert_eq!(after.tls_mode, "self-signed");
    assert_eq!(after.cloud_token.as_deref(), Some("cloud"));
    assert_eq!(after.google_identity.as_deref(), Some("aud:owner"));
    assert!(config.validate_api_token(&token).await);

    config.factory_reset().await.expect("factory reset");
    let after = config.get().await;
    assert!(after.is_setup_required());
    assert!(after.hashed_password.is_none() && after.api_token_sha256.is_none());
}

#[test]
fn every_ssh_key_line_must_be_usable() {
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
    let check = |keys: &str| validate_ssh_keys(keys).map_err(|e| e.to_string());

    assert_eq!(check(&format!("# laptop\n{KEY} me@laptop\n\n{KEY}\n")), Ok(()));
    for (bad, reason) in [
        ("", "no SSH public key"),
        ("# only a comment", "no SSH public key"),
        ("hello world", "unsupported key type"),
        ("ssh-ed25519", "missing"),
        ("ssh-ed25519 not*base64", "base64"),
        ("ssh-ed25519 AAAA", "incomplete"),
        ("ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl", "match"),
        ("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9ok", "incomplete"),
    ] {
        let error = check(bad).expect_err(bad);
        assert!(error.contains(reason), "{bad:?}: {error}");
    }
    let error = check(&format!("{KEY}\nssh-ed25519 AAAA")).expect_err("second line is broken");
    assert!(error.contains("line 2"), "{error}");
}

#[test]
fn cloud_offer_must_carry_the_google_identity() {
    let offer = serde_json::json!({ "sd": "c2Rw", "ip": null, "iceServers": [] });
    assert!(serde_json::from_value::<WebRTCSessionRequest>(offer.clone()).is_err());

    for name in ["OidcGoogle", "oidcGoogle"] {
        let mut offer = offer.clone();
        offer[name] = serde_json::Value::Null;
        assert!(serde_json::from_value::<WebRTCSessionRequest>(offer.clone()).is_err());
        offer[name] = "token".into();
        let request: WebRTCSessionRequest = serde_json::from_value(offer).expect("offer");
        assert_eq!(request.oidc_google, "token");
    }
}

#[tokio::test]
async fn logins_work_when_they_cannot_be_saved() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("sessions.json");
    let sessions = LoginSessions::load(&path);
    let old = sessions.create(1_000).await;

    // Stands in for a full partition: the temp file cannot be opened.
    std::fs::create_dir(path.with_extension("tmp")).expect("block writes");
    let new = sessions.create(1_000).await;
    assert!(sessions.find(&new, 1_001).await.is_some());

    sessions.clear().await.expect("clear");
    assert!(sessions.find(&new, 1_001).await.is_none());
    assert!(LoginSessions::load(&path).find(&old, 1_001).await.is_none());
}

/// A handler is dropped when its browser disconnects, at whatever await it is.
#[tokio::test]
async fn an_abandoned_save_leaves_file_and_memory_equal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = manager(&dir);
    for polls in 1..12 {
        let before = config.get().await.jiggler_enabled;
        let mut update = Box::pin(config.update(|c| c.jiggler_enabled = !before));
        for _ in 0..polls {
            if futures_util::poll!(&mut update).is_ready() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        drop(update);
        // Rejected, so it writes nothing, but it waits for a running save.
        config.update(|c| c.tls_mode = "bad".to_string()).await.expect_err("rejected");
        let saved = manager(&dir);
        saved.load().await.expect("load");
        assert_eq!(saved.get().await.jiggler_enabled, config.get().await.jiggler_enabled);
    }
}
