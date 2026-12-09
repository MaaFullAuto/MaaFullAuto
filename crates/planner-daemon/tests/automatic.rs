#![cfg(windows)]
mod support;
use planner_core::{config::Snapshot, state::Store};
use planner_daemon::{
    Endpoint, Options, Result,
    actor::{self, Handle, Running},
    maintenance as m,
    protocol::Request,
    runtime::{Execution, ManagedWorker, Prepared, Runtime},
};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    apk::ApkInfo,
    game_update::{LatestApk, UnitReport, UnitStatus},
};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicI64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
struct Fixture {
    now: AtomicI64,
    clock_started: Option<Instant>,
    game_started: Option<std::sync::mpsc::SyncSender<()>>,
    game: AtomicUsize,
    resources: AtomicUsize,
    cache: AtomicUsize,
}
impl Runtime for Fixture {
    fn now(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
            + self
                .clock_started
                .map_or(0, |start| start.elapsed().as_secs() as i64)
    }
    fn prepare(
        &self,
        _: &str,
        _: &Execution,
        _: &Snapshot,
        _: &Path,
        _: &Cancellation,
    ) -> Result<Prepared> {
        Err("fixture forbids real runtime".into())
    }
    fn start(&self, _: &Prepared, _: &Path) -> Result<Box<dyn ManagedWorker>> {
        Err("fixture forbids Core".into())
    }
    fn emulators(&self, _: &Snapshot) -> Result<Value> {
        Ok(json!([]))
    }
}
impl m::Backend for Fixture {
    fn execute(
        &self,
        request: &m::Request,
        config: &Snapshot,
        context: &m::Context,
        _: &Cancellation,
        _: &dyn m::Barriers,
    ) -> Result<m::Outcome> {
        let response = match request {
            m::Request::CacheClean => {
                assert!(!context.protection_paths.is_empty());
                self.cache.fetch_add(1, Ordering::SeqCst);
                m::Response::Cache(Default::default())
            }
            m::Request::GameUpdate => {
                let profiles = request.admission(config)?.profiles;
                assert_eq!(profiles, ["fixture", "second"]);
                self.game.fetch_add(1, Ordering::SeqCst);
                if let Some(started) = &self.game_started {
                    let _ = started.try_send(());
                }
                m::Response::Game(m::GameReport {
                    latest: LatestApk {
                        url: "https://fixture.invalid/latest".into(),
                        metadata: ApkInfo {
                            package: "com.hypergryph.arknights".into(),
                            version_code: 1,
                            version_name: "1".into(),
                        },
                        checked_at: 1000,
                    },
                    units: profiles
                        .into_iter()
                        .enumerate()
                        .map(|(index, profile)| m::GameUnit {
                            apk: UnitReport {
                                profile,
                                index: Some(index as u32),
                                status: UnitStatus::NotRunning,
                                current: None,
                                reason: Some("fixture stopped device".into()),
                            },
                            resources: m::ResourceStatus::NotRequested,
                        })
                        .collect(),
                    recovery_required: false,
                })
            }
            m::Request::GameResources {
                profile,
                instance_index,
                ..
            } => {
                assert_eq!(profile, "second");
                assert_eq!(*instance_index, 1);
                self.resources.fetch_add(1, Ordering::SeqCst);
                m::Response::GameResources(m::GameResourcesReport {
                    profile: profile.clone(),
                    resources: m::ResourceStatus::Pending {
                        reason: Some("fixture timeout".into()),
                    },
                    recovery_required: false,
                })
            }
            _ => return Err("unexpected automatic method".into()),
        };
        Ok(m::Outcome {
            response,
            pins: vec![],
            asset_pins: vec![],
        })
    }
}
struct Guard(Option<Running>);
impl Guard {
    fn handle(&self) -> &Handle {
        &self.0.as_ref().unwrap().handle
    }
    fn stop(mut self) {
        let running = self.0.take().unwrap();
        running
            .handle
            .sender
            .send(actor::Message::Drain(false, false))
            .unwrap();
        assert_eq!(running.join.join().unwrap(), 0);
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(running) = self.0.take() {
            let _ = running
                .handle
                .sender
                .send(actor::Message::Drain(true, false));
            let _ = running.join.join();
        }
    }
}
fn start(root: &Path, fixture: Arc<Fixture>) -> Guard {
    Guard(Some(
        actor::start_with_maintenance(
            Options {
                config: root.join("config.toml"),
                state_dir: root.join("daemon"),
                web_port: None,
                web_address: None,
            },
            Endpoint {
                version: 1,
                address: "127.0.0.1:1".parse().unwrap(),
                token: "0".repeat(64),
                generation: "0".repeat(64),
                pid: 1,
                started_at: "fixture".into(),
            },
            fixture.clone(),
            Some(fixture),
        )
        .unwrap(),
    ))
}
fn rpc(handle: &Handle, method: &str, params: Value) -> Value {
    handle
        .call(Request {
            request_id: "fixture".into(),
            method: method.into(),
            params,
        })
        .unwrap()
}
fn wait(handle: &Handle, condition: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let value = rpc(handle, "daemon.status", json!({}));
        if condition(&value) {
            return value;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "timeout {value}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn at(hour: u32, minute: u32) -> i64 {
    use chrono::TimeZone;
    chrono_tz::Asia::Shanghai
        .with_ymd_and_hms(2026, 11, 14, hour, minute, 0)
        .unwrap()
        .timestamp()
}
fn setup(root: &Path, game: bool) {
    fs::create_dir_all(root.join("mumu/nx_main")).unwrap();
    for name in ["MuMuManager.exe", "adb.exe"] {
        fs::write(
            root.join("mumu/nx_main").join(name),
            "fixture never execute",
        )
        .unwrap();
    }
    let documents = planner_core::config::workspace::Documents {
        daemon: support::daemon_config(&format!(
            "maintenance={game}\ncleanup=true\nmumu={}\nruntime_directory={}\n",
            json!(root.join("mumu").to_string_lossy()),
            json!(root.join("runtime").to_string_lossy())
        )),
        accounts: ["fixture", "second", "disabled"]
            .into_iter()
            .map(|name| {
                (
                    name.into(),
                    format!("name='{name}'\nenabled={}\n", name != "disabled"),
                )
            })
            .collect(),
    };
    planner_core::config::publish_source(
        &root.join("config.toml"),
        &documents.encode().unwrap(),
        None,
    )
    .unwrap();
}
#[test]
fn maintenance_wakes_at_its_deadline_without_an_rpc() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), true);
    let (started, notified) = std::sync::mpsc::sync_channel(1);
    let fixture = Arc::new(Fixture {
        now: AtomicI64::new(at(11, 0) - 2),
        clock_started: Some(Instant::now()),
        game_started: Some(started),
        game: AtomicUsize::new(0),
        resources: AtomicUsize::new(0),
        cache: AtomicUsize::new(0),
    });
    let daemon = start(root.path(), fixture.clone());
    notified.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(fixture.game.load(Ordering::SeqCst), 1);
    assert!(fixture.now() >= at(11, 0));
    daemon.stop();
}

#[test]
fn automatic_game_and_idle_cache_are_durable_once_only_and_never_start_stopped_instances() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), true);
    let fixture = Arc::new(Fixture {
        now: AtomicI64::new(at(10, 59)),
        clock_started: None,
        game_started: None,
        game: AtomicUsize::new(0),
        resources: AtomicUsize::new(0),
        cache: AtomicUsize::new(0),
    });
    // An upgrade must restore a timer advanced solely by the old morning login rule.
    let mut store = Store::open(&root.path().join("daemon/state")).unwrap();
    let snapshot = Snapshot::load(&root.path().join("config.toml")).unwrap();
    store
        .put_fact(
            "maintenance.clock",
            "game",
            None,
            json!({
                "revision":snapshot.revision, "next_at":at(11,0)+86400,
                "operation_id":null, "pending_at":null, "last_operation_id":null, "last_status":null
            }),
        )
        .unwrap();
    store
        .put_fact(
            "maintenance.login",
            "current",
            None,
            json!({"day":"2026-11-14"}),
        )
        .unwrap();
    drop(store);
    let daemon = start(root.path(), fixture.clone());
    wait(daemon.handle(), |value| {
        value["maintenance_timers"]["game"]["next_at"] == at(11, 0)
    });
    let methods = rpc(daemon.handle(), "api.describe", json!({}));
    let methods = methods["methods"].as_array().unwrap();
    assert!(methods.contains(&json!("game.inspect")));
    assert!(!methods.contains(&json!("game.update")));
    for params in [
        json!({"idempotency_key":"manual-all"}),
        json!({"idempotency_key":"manual-one","profiles":["fixture"]}),
    ] {
        let error = daemon
            .handle()
            .call(Request {
                request_id: "manual".into(),
                method: "game.update".into(),
                params,
            })
            .unwrap_err();
        assert_eq!(error.code, planner_daemon::protocol::Code::NotFound);
    }
    assert_eq!(fixture.game.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.cache.load(Ordering::SeqCst), 0);
    fixture.now.store(at(11, 0), Ordering::SeqCst);
    wait(daemon.handle(), |value| {
        fixture.game.load(Ordering::SeqCst) == 1
            && value["operations"].as_array().is_some_and(Vec::is_empty)
    });
    fixture.now.store(at(11, 0) + 1, Ordering::SeqCst);
    wait(daemon.handle(), |value| {
        fixture.cache.load(Ordering::SeqCst) == 1
            && value["maintenance_timers"]["game"]["last_status"] == "failed"
            && value["operations"].as_array().is_some_and(Vec::is_empty)
    });
    fixture.now.store(at(11, 0) + 2, Ordering::SeqCst);
    wait(daemon.handle(), |value| {
        value["maintenance_timers"]["cache"]["last_status"] == "succeeded"
    });
    daemon.stop();
    let daemon = start(root.path(), fixture.clone());
    fixture.now.store(at(11, 0) + 120, Ordering::SeqCst);
    wait(daemon.handle(), |value| {
        value["maintenance_timers"]["game"]["operation_id"].is_null()
    });
    assert_eq!(fixture.game.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.cache.load(Ordering::SeqCst), 1);
    daemon.stop();
}
#[test]
fn pending_today_survives_an_unrelated_configuration_edit_and_restart() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), true);
    let config_path = root.path().join("config.toml");
    let previous = Snapshot::load(&config_path).unwrap();
    let mut store = Store::open(&root.path().join("daemon/state")).unwrap();
    store
        .put_fact(
            "maintenance.clock",
            "game",
            None,
            json!({
                "revision":previous.revision, "next_at":at(11,0)+86400, "pending_at":at(11,0),
                "operation_id":null, "last_operation_id":null, "last_status":null
            }),
        )
        .unwrap();
    drop(store);
    let mut documents = planner_core::config::workspace::read(&config_path).unwrap();
    documents.daemon.push_str("# unrelated settings edit\n");
    let updated = planner_core::config::publish_source(
        &config_path,
        &documents.encode().unwrap(),
        Some(&previous.revision),
    )
    .unwrap();
    assert_ne!(updated.revision, previous.revision);

    let fixture = Arc::new(Fixture {
        now: AtomicI64::new(at(11, 5)),
        clock_started: None,
        game_started: None,
        game: AtomicUsize::new(0),
        resources: AtomicUsize::new(0),
        cache: AtomicUsize::new(0),
    });
    let daemon = start(root.path(), fixture.clone());
    wait(daemon.handle(), |status| {
        fixture.game.load(Ordering::SeqCst) == 1
            && status["maintenance_timers"]["game"]["pending_at"].is_null()
    });
    daemon.stop();
    let store = Store::open(&root.path().join("daemon/state")).unwrap();
    assert!(
        store
            .find(&format!("automatic-game:{}", at(11, 0)))
            .unwrap()
            .is_some()
    );
}
#[test]
fn completed_daily_exempts_the_apk_batch_but_pending_resources_run_independently() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), true);
    let now = at(10, 59);
    let fixture = Arc::new(Fixture {
        now: AtomicI64::new(now),
        clock_started: None,
        game_started: None,
        game: AtomicUsize::new(0),
        resources: AtomicUsize::new(0),
        cache: AtomicUsize::new(0),
    });
    let mut store = Store::open(&root.path().join("daemon/state")).unwrap();
    store
        .put_fact(
            "maintenance.exemption",
            "latest",
            None,
            json!({
                "day":"2026-11-14", "profile":"fixture", "occurrence_id":"daily-run",
                "attempt_id":"attempt", "finished_at":at(6, 10)
            }),
        )
        .unwrap();
    store
        .put_fact(
            "game.resource.pending",
            "second",
            None,
            json!({
                "target":{"package":"com.hypergryph.arknights","version_code":1,"version_name":"1"},
                "instance_index":1,"operation_id":"previous-batch"
            }),
        )
        .unwrap();
    drop(store);
    let daemon = start(root.path(), fixture.clone());
    wait(daemon.handle(), |value| {
        value["maintenance_timers"]["game"]["next_at"] == at(11, 0) + 86400
    });
    fixture.now.store(at(11, 0) + 1, Ordering::SeqCst);
    wait(daemon.handle(), |value| {
        value["maintenance_exemption"]["attempt_id"] == "attempt"
            && value["game_resources_pending"]["second"].is_object()
            && fixture.resources.load(Ordering::SeqCst) == 1
    });
    assert_eq!(fixture.game.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.cache.load(Ordering::SeqCst), 0);
    fixture.now.store(now + 301, Ordering::SeqCst);
    wait(daemon.handle(), |_| {
        fixture.resources.load(Ordering::SeqCst) == 2
    });
    assert_eq!(fixture.game.load(Ordering::SeqCst), 0);
    fixture.now.store(at(0, 0) + 86400, Ordering::SeqCst);
    wait(daemon.handle(), |value| {
        value["maintenance_exemption"].is_null()
    });
    assert_eq!(fixture.game.load(Ordering::SeqCst), 0);
    daemon.stop();
}
