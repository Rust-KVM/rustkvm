use rustkvm::config::Config;
use rustkvm::config::persistence::ConfigPersistence;

async fn write_config(dir: &std::path::Path, extra: &str) -> ConfigPersistence {
    let path = dir.join("config.toml");
    let base = toml::to_string_pretty(&Config::default()).expect("serialize defaults");
    std::fs::write(&path, format!("{extra}\n{base}")).expect("write config");
    ConfigPersistence::with_path(path)
}

#[tokio::test]
async fn deprecated_ai_enabled_is_ignored() {
    let dir = tempfile::tempdir().expect("tempdir");
    let persistence = write_config(dir.path(), "ai_enabled = false").await;
    let loaded = persistence.load().await.expect("deprecated key must not fail load");
    assert_eq!(loaded.audio_enabled, Config::default().audio_enabled);

    persistence.save(&loaded).await.expect("save");
    let rewritten = std::fs::read_to_string(persistence.path()).expect("read back");
    assert!(!rewritten.contains("ai_enabled"), "deprecated key survived save");
}

#[tokio::test]
async fn deprecated_ai_group_is_ignored() {
    let dir = tempfile::tempdir().expect("tempdir");
    let extra = "ai_enabled = true\nai_model = \"claude-opus-4-8\"\nai_extra = 3";
    let persistence = write_config(dir.path(), extra).await;
    let loaded = persistence.load().await.expect("ai_* keys must not fail load");

    persistence.save(&loaded).await.expect("save");
    let rewritten = std::fs::read_to_string(persistence.path()).expect("read back");
    assert!(!rewritten.contains("ai_"), "deprecated keys survived save");
}

#[tokio::test]
async fn deprecated_lcd_settings_are_ignored() {
    let dir = tempfile::tempdir().expect("tempdir");
    let extra = "display_rotation = \"270\"\ndisplay_max_brightness = 64\ndisplay_dim_after_sec = 120\ndisplay_off_after_sec = 1800";
    let persistence = write_config(dir.path(), extra).await;
    let loaded = persistence.load().await.expect("display_* keys must not fail load");

    persistence.save(&loaded).await.expect("save");
    let rewritten = std::fs::read_to_string(persistence.path()).expect("read back");
    for key in [
        "display_rotation",
        "display_max_brightness",
        "display_dim_after_sec",
        "display_off_after_sec",
    ] {
        assert!(!rewritten.contains(key), "{key} survived save");
    }
}

#[tokio::test]
async fn unknown_fields_are_still_rejected() {
    let dir = tempfile::tempdir().expect("tempdir");
    let persistence = write_config(dir.path(), "bogus_field = 1").await;
    let err = persistence.load().await.expect_err("typo must still be rejected");
    assert!(format!("{err:?}").contains("bogus_field"), "{err:?}");
}
