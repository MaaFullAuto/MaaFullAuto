#![cfg(windows)]
#[test]
fn published_configuration_and_auth_examples_validate_and_keep_automation_disabled() {
    use planner_core::config::Snapshot;
    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let profiles = root.path().join("profiles");
    std::fs::create_dir(&profiles).unwrap();
    for (name, contents) in [
        (
            "example.toml",
            include_str!("../../../examples/profiles/example.toml"),
        ),
        (
            "reference.toml",
            include_str!("../../../examples/profiles/reference.toml"),
        ),
    ] {
        std::fs::write(profiles.join(name), contents).unwrap();
    }
    std::fs::write(
        &config_path,
        planner_core::config::workspace::DEFAULT_CONFIG,
    )
    .unwrap();
    let snapshot = Snapshot::load(&config_path).unwrap();
    assert_eq!(snapshot.config.profiles.len(), 2);
    assert!(!snapshot.config.schedules.is_empty());
    assert!(
        snapshot
            .config
            .profiles
            .iter()
            .all(|profile| !profile.enabled)
    );
    assert!(
        snapshot
            .config
            .schedules
            .iter()
            .all(|schedule| !schedule.enabled)
    );
    assert!(!snapshot.config.game_update.enabled);
    assert!(!snapshot.config.cleanup.enabled);
    let auth: skland_api::AuthInfo =
        serde_json::from_str(include_str!("../../../examples/auth/example.json")).unwrap();
    auth.validate().unwrap();
}
