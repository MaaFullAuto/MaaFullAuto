use super::start_with_maintenance;
use crate::protocol::{Code, Request};
use crate::{Endpoint, Options, random_id};
use planner_core::config::{self};
use planner_core::state::Store;
use serde_json::json;
use std::fs;
use std::sync::Arc;

#[test]
fn configuration_summary_uses_the_active_revision_and_save_returns_the_applied_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("config.toml");
    let state_dir = root.path().join("state-dir");
    Store::open_workspace(&state_dir)
        .unwrap()
        .put_fact(
            "account.login",
            "fixture",
            None,
            json!({"profile":"fixture","observedAt":1730000000,"result":"succeeded"}),
        )
        .unwrap();
    let running = start_with_maintenance(
        Options {
            config: config_path.clone(),
            state_dir,
            web_port: None,
            web_address: None,
        },
        Endpoint {
            version: 1,
            address: "127.0.0.1:1".parse().unwrap(),
            token: random_id(),
            generation: random_id(),
            started_at: String::new(),
            pid: std::process::id(),
        },
        Arc::new(crate::runtime::NativeRuntime {
            public: Default::default(),
            executable: std::env::current_exe().unwrap(),
        }),
        None,
    )
    .unwrap();
    let call = |method: &str, params| {
        running.handle.call(Request {
            request_id: random_id(),
            method: method.into(),
            params,
        })
    };
    assert_eq!(
        call("config.summary", json!({})).unwrap_err().code,
        Code::Conflict
    );
    fs::write(&config_path, config::workspace::DEFAULT_CONFIG).unwrap();
    let account_path = root.path().join("profiles/fixture.toml");
    fs::create_dir(account_path.parent().unwrap()).unwrap();
    fs::write(&account_path, "name='fixture'").unwrap();
    assert_eq!(
        call("config.summary", json!({})).unwrap_err().code,
        Code::InvalidConfig
    );

    let applied = call("config.reload", json!({})).unwrap();
    let saved = call(
        "profile.save",
        json!({
            "expected_revision": applied["revision"], "originalName": "fixture",
            "profile": {"name":"renamed", "character":"已保存"},
        }),
    )
    .unwrap();
    assert_ne!(saved["revision"], applied["revision"]);
    assert_eq!(saved["profiles"][0]["name"], "renamed");
    assert_eq!(saved["profiles"][0]["characterName"], "已保存");
    assert_eq!(
        saved["profiles"][0]["lastLogin"],
        "2024-10-27T03:33:20+00:00"
    );
    assert_eq!(saved["profiles"][0]["lastResult"], "succeeded");
    assert_eq!(saved["orphanProfiles"], json!([]));
    let renamed_path = account_path.with_file_name("renamed.toml");
    fs::write(&renamed_path, "name='renamed'\ncharacter='外部编辑'").unwrap();
    assert_eq!(call("config.summary", json!({})).unwrap(), saved);

    call("config.reload", json!({})).unwrap();
    let reloaded = call("config.summary", json!({})).unwrap();
    assert_ne!(reloaded["revision"], saved["revision"]);
    assert_eq!(reloaded["profiles"][0]["characterName"], "外部编辑");
    call("daemon.stop", json!({})).unwrap();
    assert_eq!(running.join.join().unwrap(), 0);
}

#[test]
fn idle_event_subscribers_release_slots_on_drop() {
    let root = tempfile::tempdir().unwrap();
    let running = start_with_maintenance(
        Options {
            config: root.path().join("config.toml"),
            state_dir: root.path().join("state"),
            web_port: None,
            web_address: None,
        },
        Endpoint {
            version: 1,
            address: "127.0.0.1:1".parse().unwrap(),
            token: random_id(),
            generation: random_id(),
            started_at: String::new(),
            pid: std::process::id(),
        },
        Arc::new(crate::runtime::NativeRuntime {
            public: Default::default(),
            executable: std::env::current_exe().unwrap(),
        }),
        None,
    )
    .unwrap();

    for _ in 0..16 {
        let subscription = running.handle.subscribe(0).unwrap();
        drop(subscription);
    }
    let held: Vec<_> = (0..8)
        .map(|_| running.handle.subscribe(0).unwrap())
        .collect();
    assert_eq!(running.handle.subscribe(0).err().unwrap().code, Code::Busy);
    drop(held);
    let reopened = running.handle.subscribe(0).unwrap();
    drop(reopened);

    running
        .handle
        .call(Request {
            request_id: random_id(),
            method: "daemon.stop".into(),
            params: json!({}),
        })
        .unwrap();
    assert_eq!(running.join.join().unwrap(), 0);
}
