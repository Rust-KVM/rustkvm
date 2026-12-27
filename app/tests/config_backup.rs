use std::path::Path;

use rustkvm::config::persistence::ConfigPersistence;

async fn device_with_password(dir: &Path) -> ConfigPersistence {
    let persistence = ConfigPersistence::with_path(dir.join("config.toml"));
    let mut config = persistence.load().await.expect("a fresh device starts with defaults");
    config.local_auth_mode = "password".to_string();
    config.hashed_password = Some("hash".to_string());
    persistence.save(&config).await.expect("save");
    persistence
}

#[tokio::test]
async fn damaged_config_falls_back_to_the_last_saved_one() {
    for damage in ["", "local_auth_mode = \"pass", "bogus_field = 1", "local_auth_mode = 5"] {
        let dir = tempfile::tempdir().expect("tempdir");
        let persistence = device_with_password(dir.path()).await;
        std::fs::write(persistence.path(), damage).expect("damage the file");

        let config = persistence.load().await.expect("must start on the last good copy");
        assert_eq!(config.local_auth_mode, "password", "after {damage:?}");
        assert_eq!(config.hashed_password.as_deref(), Some("hash"), "after {damage:?}");
    }
}

#[tokio::test]
async fn a_valid_manual_edit_becomes_the_last_good_copy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let persistence = device_with_password(dir.path()).await;
    let edited = std::fs::read_to_string(persistence.path())
        .expect("read")
        .replace("hashed_password = \"hash\"", "hashed_password = \"edited\"");
    std::fs::write(persistence.path(), edited).expect("edit");
    persistence.load().await.expect("edited file is valid");

    std::fs::write(persistence.path(), "").expect("damage the file");
    let config = persistence.load().await.expect("must start on the last good copy");
    assert_eq!(config.hashed_password.as_deref(), Some("edited"));
}

#[tokio::test]
async fn a_deleted_config_resets_the_device() {
    let dir = tempfile::tempdir().expect("tempdir");
    let persistence = device_with_password(dir.path()).await;
    std::fs::remove_file(persistence.path()).expect("delete");

    let config = persistence.load().await.expect("load");
    assert!(config.is_setup_required());
    persistence.save(&config).await.expect("save");
    std::fs::write(persistence.path(), "").expect("damage the file");
    let config = persistence.load().await.expect("load");
    assert!(config.hashed_password.is_none(), "the old password came back");
}
