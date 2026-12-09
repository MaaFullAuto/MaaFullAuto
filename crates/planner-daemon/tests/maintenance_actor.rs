#![cfg(windows)]
mod support;
use planner_core::config::Snapshot;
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
    core::{RunReport, RunSpec, Task, TransportOutcome},
    game_update::{InstallNotice, LatestApk, UnitReport, UnitStatus},
    snapshots::{Kind, SnapshotStore},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
static LOCK: Mutex<()> = Mutex::new(());
struct RuntimeFixture(Arc<AtomicI64>);
impl Runtime for RuntimeFixture {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn prepare(
        &self,
        _: &str,
        _: &Execution,
        _: &Snapshot,
        _: &Path,
        _: &Cancellation,
    ) -> Result<Prepared> {
        Err("fixture: never connect a device".into())
    }
    fn start(&self, _: &Prepared, _: &Path) -> Result<Box<dyn ManagedWorker>> {
        Err("fixture: no Core".into())
    }
    fn emulators(&self, _: &Snapshot) -> Result<Value> {
        Ok(json!([]))
    }
}
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Backend {
    now: Arc<AtomicI64>,
    hold: AtomicBool,
    installed: AtomicBool,
    admitted: AtomicBool,
    calls: AtomicUsize,
    mode: u8,
    executable: PathBuf,
    snapshot: Mutex<Option<String>>,
}
fn target() -> ApkInfo {
    ApkInfo {
        package: "com.hypergryph.arknights".into(),
        version_code: 200,
        version_name: "2.7.91".into(),
    }
}
impl m::Backend for Backend {
    fn execute(
        &self,
        request: &m::Request,
        config: &Snapshot,
        context: &m::Context,
        cancel: &Cancellation,
        barriers: &dyn m::Barriers,
    ) -> Result<m::Outcome> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if matches!(request, m::Request::CacheClean) {
            assert!(!context.protection_paths.is_empty());
            return Ok(m::Outcome {
                response: m::Response::Cache(Default::default()),
                pins: vec![],
                asset_pins: vec![],
            });
        }
        if matches!(request, m::Request::GameInspect { .. }) {
            return Ok(m::Outcome {
                response: m::Response::Game(m::GameReport {
                    latest: LatestApk {
                        url: "https://fixture.invalid/latest".into(),
                        metadata: target(),
                        checked_at: 1000,
                    },
                    units: vec![m::GameUnit {
                        apk: UnitReport {
                            profile: "fixture".into(),
                            index: Some(7),
                            status: UnitStatus::NotRunning,
                            current: None,
                            reason: Some("not running".into()),
                        },
                        resources: m::ResourceStatus::NotRequested,
                    }],
                    recovery_required: false,
                }),
                pins: vec![],
                asset_pins: vec![],
            });
        }
        if matches!(request, m::Request::GameUpdate) {
            if context.apk_exclusions.profiles.contains("fixture") {
                assert_eq!(
                    context
                        .apk_exclusions
                        .indices
                        .iter()
                        .copied()
                        .collect::<Vec<_>>(),
                    [7]
                );
                assert!(!context.apk_exclusions.profiles.contains("other"));
                return Ok(m::Outcome {
                    response: m::Response::Game(m::GameReport {
                        latest: LatestApk {
                            url: "https://fixture.invalid/latest".into(),
                            metadata: target(),
                            checked_at: 1000,
                        },
                        units: request
                            .admission(config)?
                            .profiles
                            .into_iter()
                            .enumerate()
                            .map(|(i, profile)| m::GameUnit {
                                apk: UnitReport {
                                    profile,
                                    index: Some(7 + i as u32),
                                    status: if i == 0 {
                                        UnitStatus::Unavailable
                                    } else {
                                        UnitStatus::UpToDate
                                    },
                                    current: if i == 0 { None } else { Some(target()) },
                                    reason: None,
                                },
                                resources: m::ResourceStatus::NotRequested,
                            })
                            .collect(),
                        recovery_required: false,
                    }),
                    pins: vec![],
                    asset_pins: vec![],
                });
            }
            barriers.before_install(&InstallNotice {
                instance: None,
                profile: "fixture".into(),
                instance_index: 7,
                target: target(),
            })?;
            self.installed.store(true, Ordering::SeqCst);
            if self.mode == 0 {
                while self.hold.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Err("fixture: unknown install after cancellation".into());
            }
            let units = request
                .admission(config)?
                .profiles
                .iter()
                .enumerate()
                .map(|(i, profile)| m::GameUnit {
                    apk: UnitReport {
                        profile: profile.clone(),
                        index: Some(7 + i as u32),
                        status: if i == 0 {
                            UnitStatus::UpdatedResourcesPending
                        } else {
                            UnitStatus::UpToDate
                        },
                        current: Some(target()),
                        reason: None,
                    },
                    resources: m::ResourceStatus::NotRequested,
                })
                .collect();
            return Ok(m::Outcome {
                response: m::Response::Game(m::GameReport {
                    latest: LatestApk {
                        url: "https://fixture.invalid/latest".into(),
                        metadata: target(),
                        checked_at: 1000,
                    },
                    units,
                    recovery_required: false,
                }),
                pins: vec![],
                asset_pins: vec![],
            });
        }
        let m::Request::GameResources { profile, .. } = request else {
            return Err("fixture unsupported operation".into());
        };
        if profile == "other" {
            return Ok(m::Outcome {
                response: m::Response::GameResources(m::GameResourcesReport {
                    profile: profile.clone(),
                    resources: m::ResourceStatus::Pending {
                        reason: Some("fixture download timed out".into()),
                    },
                    recovery_required: false,
                }),
                pins: vec![],
                asset_pins: vec![],
            });
        }
        assert_eq!(profile, "fixture");
        let source = context.operation_root.join("pin-source");
        fs::create_dir(&source)?;
        fs::create_dir(source.join("resource"))?;
        fs::write(source.join("fake.dll"), "fixture")?;
        fs::write(source.join("resource/tasks.json"), "{}")?;
        let snapshots = config.config.maa_core.directory.join("snapshots");
        let pin = SnapshotStore::new(&snapshots)?.publish_tree(&source, Kind::Resource, None)?;
        *self.snapshot.lock().unwrap() = Some(pin.snapshot.id.clone());
        let private = context.operation_root.join("resource-ready-0");
        let work = private.join("work");
        fs::create_dir_all(&work)?;
        let spec = RunSpec {
            attempt_id: format!("{}-ready-0", context.operation_id),
            library: pin.snapshot.directory.join("fake.dll"),
            expected_core_version: "fixture".into(),
            resources: vec![pin.snapshot.directory.join("resource")],
            work_dir: work.clone(),
            callbacks: work.join("callbacks.jsonl"),
            transport: planner_runtime::device::CoreTransport::mumu12(
                config.config.mumu.path.clone().unwrap(),
                7,
            ),
            adb: config
                .config
                .mumu
                .path
                .as_ref()
                .unwrap()
                .join("nx_main/adb.exe"),
            address: "127.0.0.1:16666".into(),
            touch_mode: "MiniTouch".into(),
            client_type: "Official".into(),
            tasks: vec![
                Task {
                    name: "Custom".into(),
                    params: json!({}),
                },
                Task {
                    name: "CloseDown".into(),
                    params: json!({}),
                },
            ],
            core: Default::default(),
            ocr: None,
            instance_options: BTreeMap::new(),
            execution_timeout_seconds: 60,
        };
        let notice = m::ReadinessNotice {
            operation_id: context.operation_id.clone(),
            ordinal: 0,
            profile: "fixture".into(),
            target: target(),
            spec: spec.clone(),
            dependencies: vec![m::Dependency {
                root: snapshots,
                id: pin.snapshot.id.clone(),
            }],
            worker_root: private.join("worker"),
        };
        barriers.before_readiness(&notice)?;
        // A real isolated sleep process supplies kernel PID/birth evidence. It never runs MuMu or Core.
        fs::create_dir(&notice.worker_root)?;
        let mut command = Command::new(&self.executable);
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
        let mut child = ChildGuard(command.spawn()?);
        let identity = planner_runtime::worker::ProcessIdentity {
            pid: child.0.id(),
            attempt_id: spec.attempt_id.clone(),
            created_at: planner_daemon::security::pid_started_at(child.0.id())?,
            executable: fs::canonicalize(&self.executable)?,
        };
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(notice.worker_root.join("process-identity.json"))?;
        file.write_all(&serde_json::to_vec(&identity)?)?;
        file.sync_all()?;
        drop(file);
        barriers.before_worker_admission(&notice)?;
        self.admitted.store(true, Ordering::SeqCst);
        while self.hold.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        child.0.kill()?;
        child.0.wait()?;
        if cancel.is_cancelled() {
            return Err("fixture cancellation leaves outcome unknown".into());
        }
        let events = [
            json!({"message":10001,"received_at_ms":1,"payload":{"taskid":1,"taskchain":"Custom"}}),
            json!({"message":20002,"received_at_ms":2,"payload":{"taskid":1,"taskchain":"Custom","subtask":"ProcessTask","details":{"task":"Planner@GameResources@Ready"}}}),
            json!({"message":10002,"received_at_ms":3,"payload":{"taskid":1,"taskchain":"Custom"}}),
        ];
        let mut callbacks = fs::File::create(&spec.callbacks)?;
        for event in events {
            writeln!(callbacks, "{event}")?;
        }
        callbacks.sync_all()?;
        let report = RunReport {
            attempt_id: spec.attempt_id.clone(),
            outcome: TransportOutcome::ChainsCompleted,
            task_ids: vec![1, 2],
            callbacks: spec.callbacks.clone(),
            callback_count: 3,
            enhanced_screenshot: true,
        };
        let evidence = m::readiness_proof(&notice, &report)?;
        Ok(m::Outcome {
            response: m::Response::GameResources(m::GameResourcesReport {
                profile: profile.clone(),
                resources: m::ResourceStatus::Ready {
                    target: target(),
                    evidence,
                    report,
                },
                recovery_required: false,
            }),
            pins: vec![pin],
            asset_pins: vec![],
        })
    }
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
fn wait(handle: &Handle, method: &str, params: Value, condition: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    loop {
        let value = rpc(handle, method, params.clone());
        if condition(&value) {
            return value;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "condition timeout {value}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn scheduled_update(handle: &Handle) -> String {
    let status = wait(handle, "daemon.status", json!({}), |value| {
        value["maintenance_timers"]["game"]["operation_id"].is_string()
    });
    status["maintenance_timers"]["game"]["operation_id"]
        .as_str()
        .unwrap()
        .to_owned()
}
struct Daemon {
    running: Option<Running>,
    backend: Arc<Backend>,
}
impl Daemon {
    fn handle(&self) -> &Handle {
        &self.running.as_ref().unwrap().handle
    }
    fn stop(mut self) {
        let running = self.running.take().unwrap();
        rpc(&running.handle, "daemon.stop", json!({}));
        assert_eq!(running.join.join().unwrap(), 0);
    }
}
impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            self.backend.hold.store(false, Ordering::SeqCst);
            let _ = running
                .handle
                .sender
                .try_send(actor::Message::Drain(true, false));
            let _ = running.join.join();
        }
    }
}
fn config(root: &Path, update: bool) -> String {
    planner_core::config::workspace::Documents {
        daemon: support::daemon_config(&format!(
            "maintenance={update}\nmumu={}\nruntime_directory={}\n",
            json!(root.join("mumu").to_string_lossy()),
            json!(root.join("runtime").to_string_lossy())
        )),
        accounts: [("fixture".into(), "name='fixture'\nenabled=true\n".into())].into(),
    }
    .encode()
    .unwrap()
}
fn setup(root: &Path, update: bool) {
    fs::create_dir_all(root.join("mumu/nx_main")).unwrap();
    for file in ["MuMuManager.exe", "adb.exe"] {
        fs::write(
            root.join("mumu/nx_main").join(file),
            "fixture, never execute",
        )
        .unwrap();
    }
    let config = config(root, update);
    planner_core::config::publish_source(&root.join("config.toml"), &config, None).unwrap();
}
fn enable_second_account(root: &Path) {
    let config_path = root.join("config.toml");
    let mut documents = planner_core::config::workspace::read(&config_path).unwrap();
    documents
        .accounts
        .insert("other".into(), "name='other'\nenabled=true\n".into());
    planner_core::config::publish_source(&config_path, &documents.encode().unwrap(), None).unwrap();
}
fn start_daemon(root: &Path, backend: Arc<Backend>) -> Daemon {
    let running = actor::start_with_maintenance(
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
            pid: 1,
            started_at: "fixture".into(),
            generation: "0".repeat(64),
        },
        Arc::new(RuntimeFixture(backend.now.clone())),
        Some(backend.clone()),
    )
    .unwrap();
    Daemon {
        running: Some(running),
        backend,
    }
}
fn backend(root: &Path, mode: u8) -> Arc<Backend> {
    Arc::new(Backend {
        // 2026-11-14 11:00 in Shanghai.
        now: Arc::new(AtomicI64::new(1_794_625_200)),
        hold: AtomicBool::new(true),
        installed: AtomicBool::new(false),
        admitted: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        mode,
        executable: root.join("sleep.exe"),
        snapshot: Mutex::new(None),
    })
}
#[test]
fn install_ack_is_durable_cancel_retains_ownership_and_restart_never_replays() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), true);
    enable_second_account(root.path());
    let backend = backend(root.path(), 0);
    let daemon = start_daemon(root.path(), backend.clone());
    let id = scheduled_update(daemon.handle());
    wait(daemon.handle(), "daemon.status", json!({}), |_| {
        backend.installed.load(Ordering::SeqCst)
    });
    assert!(backend.installed.load(Ordering::SeqCst));
    assert!(daemon.handle().call(Request{request_id:"busy".into(),method:"execution.run".into(),params:json!({"profile":"fixture","idempotency_key":"blocked","tasks":[{"name":"Award","params":{}}]})}).is_err());
    assert!(
        daemon
            .handle()
            .call(Request {
                request_id: "clean".into(),
                method: "cache.clean".into(),
                params: json!({"idempotency_key":"clean"})
            })
            .is_err()
    );
    rpc(
        daemon.handle(),
        "operation.cancel",
        json!({"operation_id":id}),
    );
    assert_eq!(
        rpc(daemon.handle(), "operation.get", json!({"operation_id":id}))["status"],
        "running"
    );
    backend.hold.store(false, Ordering::SeqCst);
    wait(
        daemon.handle(),
        "operation.get",
        json!({"operation_id":id}),
        |value| value["status"] == "recovery_required",
    );
    daemon.stop();
    // Older versions retained the whole batch even with per-instance results.
    let mut store = planner_core::state::Store::open(&root.path().join("daemon/state")).unwrap();
    let fact = store.fact("maintenance.operation", &id).unwrap().unwrap();
    let mut value = fact.value;
    value["request"]["profiles"] = json!(["fixture", "other"]);
    let mut other_install = value["installs"]["fixture"].clone();
    other_install["profile"] = json!("other");
    other_install["instance_index"] = json!(8);
    value["installs"]["other"] = other_install;
    let mut operation = store.get(&id).unwrap().unwrap();
    operation.result = Some(json!({
        "binding":value, "kind":"game",
        "report":m::GameReport {
            latest:LatestApk { url:"https://fixture.invalid/latest".into(), metadata:target(), checked_at:1000 },
            units:vec![
                m::GameUnit {
                    apk:UnitReport { profile:"fixture".into(), index:Some(7), status:UnitStatus::RecoveryRequired, current:None, reason:None },
                    resources:m::ResourceStatus::Pending { reason:None },
                },
                m::GameUnit {
                    apk:UnitReport { profile:"other".into(), index:Some(8), status:UnitStatus::UpdatedResourcesPending, current:Some(target()), reason:None },
                    resources:m::ResourceStatus::NotRequested,
                },
            ],
            recovery_required:true,
        }
    }));
    store
        .commit_control(
            &[planner_core::state::FactChange {
                namespace: "maintenance.operation".into(),
                key: id.clone(),
                expected: Some(fact.version),
                value: Some(value),
            }],
            &[planner_core::state::OperationChange {
                operation,
                expected: Some(planner_core::state::Status::RecoveryRequired),
                at: backend.now.load(Ordering::SeqCst),
            }],
            &[],
        )
        .unwrap();
    drop(store);
    let restored = start_daemon(root.path(), backend.clone());
    let error = restored
        .handle()
        .call(Request {
            request_id: "occupied".into(),
            method: "game.inspect".into(),
            params: json!({"idempotency_key":"occupied"}),
        })
        .unwrap_err();
    assert_eq!(error.code, planner_daemon::protocol::Code::Conflict);
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    let recovered = rpc(
        restored.handle(),
        "operation.get",
        json!({"operation_id":id}),
    );
    assert_eq!(
        recovered["result"]["binding"]["installs"]["fixture"]["target"]["version_code"],
        200
    );
    assert!(
        restored
            .handle()
            .call(Request {
                request_id: "cancel".into(),
                method: "operation.cancel".into(),
                params: json!({"operation_id":id})
            })
            .is_err()
    );
    let next_day = backend.now.load(Ordering::SeqCst) + 86400;
    backend.now.store(next_day, Ordering::SeqCst);
    let status = wait(restored.handle(), "daemon.status", json!({}), |status| {
        status["maintenance_timers"]["game"]["operation_id"]
            .as_str()
            .is_some_and(|operation| operation != id)
    });
    let next_id = status["maintenance_timers"]["game"]["operation_id"]
        .as_str()
        .unwrap();
    let next = wait(
        restored.handle(),
        "operation.get",
        json!({"operation_id":next_id}),
        |op| op["status"] == "failed",
    );
    assert_eq!(
        next["result"]["report"]["units"][0]["apk"]["status"],
        "unavailable"
    );
    assert_eq!(
        next["result"]["report"]["units"][1]["apk"]["status"],
        "up_to_date"
    );
    restored.stop();
}
#[test]
fn readiness_identity_and_real_exit_precede_clear_pending_and_pin_release() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), true);
    enable_second_account(root.path());
    fs::write(
        root.path().join("sleep.c"),
        "#include <windows.h>\nint main(void){Sleep(60000);return 0;}",
    )
    .unwrap();
    assert!(
        Command::new("cl.exe")
            .arg("/nologo")
            .arg(root.path().join("sleep.c"))
            .arg(format!("/Fe:{}", root.path().join("sleep.exe").display()))
            .arg(format!("/Fo:{}", root.path().join("sleep.obj").display()))
            .status()
            .unwrap()
            .success()
    );
    let backend = backend(root.path(), 1);
    let daemon = start_daemon(root.path(), backend.clone());
    let start = Instant::now();
    while !backend.admitted.load(Ordering::SeqCst) {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        rpc(daemon.handle(), "daemon.status", json!({}))["game_resources_pending"]["fixture"]["target"]
            ["version_code"],
        200
    );
    let timers = rpc(daemon.handle(), "daemon.status", json!({}));
    let game = &timers["maintenance_timers"]["game"];
    let batch = game["last_operation_id"]
        .as_str()
        .or_else(|| game["operation_id"].as_str())
        .unwrap()
        .to_owned();
    assert_eq!(
        rpc(
            daemon.handle(),
            "operation.get",
            json!({"operation_id":batch})
        )["status"],
        "succeeded"
    );
    let operations = wait(daemon.handle(), "operation.list", json!({}), |value| {
        value.as_array().unwrap().iter().any(|op| {
            op["request"]["action"] == "game.resources"
                && op["request"]["profile"] == "other"
                && op["status"] == "failed"
        })
    });
    let id = operations
        .as_array()
        .unwrap()
        .iter()
        .find(|op| {
            op["request"]["action"] == "game.resources" && op["request"]["profile"] == "fixture"
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        rpc(daemon.handle(), "operation.get", json!({"operation_id":id}))["status"],
        "running"
    );
    let snapshot = backend.snapshot.lock().unwrap().clone().unwrap();
    let pin_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(
            root.path()
                .join("runtime/snapshots/.pins")
                .join(format!("{snapshot}.lock")),
        )
        .unwrap();
    assert!(fs2::FileExt::try_lock_exclusive(&pin_lock).is_err());
    backend.hold.store(false, Ordering::SeqCst);
    let result = wait(
        daemon.handle(),
        "operation.get",
        json!({"operation_id":id}),
        |value| value["status"] == "succeeded",
    );
    assert_eq!(result["result"]["report"]["resources"]["status"], "ready");
    let status = rpc(daemon.handle(), "daemon.status", json!({}));
    assert!(status["game_resources_pending"]["fixture"].is_null());
    assert!(status["game_resources_pending"]["other"].is_object());
    assert!(fs2::FileExt::try_lock_exclusive(&pin_lock).is_ok());
    daemon.stop();
}
#[test]
fn closed_instance_is_partial_failure_without_install_or_worker() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), false);
    let backend = backend(root.path(), 0);
    let daemon = start_daemon(root.path(), backend.clone());
    let ack = rpc(
        daemon.handle(),
        "game.inspect",
        json!({"idempotency_key":"inspect"}),
    );
    let id = ack["operation_id"].as_str().unwrap();
    let result = wait(
        daemon.handle(),
        "operation.get",
        json!({"operation_id":id}),
        |value| value["status"] == "failed",
    );
    assert_eq!(
        result["result"]["report"]["units"][0]["apk"]["status"],
        "not_running"
    );
    assert!(!backend.installed.load(Ordering::SeqCst));
    assert!(!backend.admitted.load(Ordering::SeqCst));
    daemon.stop();
}
