use planner_core::config::workspace::DEFAULT_CONFIG;

/// A complete daemon document with the test's top-level settings and planning table.
pub fn daemon_config(settings: &str) -> String {
    let mut daemon: toml::Table = toml::from_str(DEFAULT_CONFIG).unwrap();
    daemon.extend(toml::from_str::<toml::Table>(settings).unwrap());
    toml::to_string(&daemon).unwrap()
}
