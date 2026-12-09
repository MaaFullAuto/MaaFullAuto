use planner_core::{
    config::{Snapshot, publish_source, workspace::Documents},
    state::Store,
};
use planner_daemon::{
    Endpoint, Options, Result,
    actor::{self, Handle},
    daily::{DailyFailure, DailyRequest, FailureKind},
    protocol::Request,
    runtime::{Binding, Execution, ManagedWorker, Prepared, Runtime},
};
use planner_runtime::{
    cancellation::Cancellation,
    core::{RunReport, RunSpec, TransportOutcome},
    worker::Event,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
struct Control {
    hold_ready: AtomicBool,
    spawned: AtomicBool,
    exit: AtomicBool,
    cancelled: AtomicBool,
    started: AtomicUsize,
    wrong_exit: AtomicBool,
}

struct Worker {
    control: Arc<Control>,
    ready: bool,
    id: String,
}

impl ManagedWorker for Worker {
    fn poll(&mut self) -> Result<Vec<Event>> {
        if self.control.hold_ready.load(SeqCst) {
            return Ok(vec![]);
        }
        Ok(if std::mem::replace(&mut self.ready, true) {
            vec![]
        } else {
            vec![Event::Ready]
        })
    }
    fn admit(&mut self, allowed: bool) -> Result<()> {
        if allowed {
            self.control.started.fetch_add(1, SeqCst);
        }
        Ok(())
    }
    fn cancel(&mut self) -> Result<()> {
        self.control.cancelled.store(true, SeqCst);
        Ok(())
    }
    fn try_exit(&mut self) -> Result<Option<bool>> {
        Ok(self
            .control
            .exit
            .load(SeqCst)
            .then(|| !self.control.wrong_exit.load(SeqCst)))
    }
    fn report(&self) -> Option<RunReport> {
        (!self.control.wrong_exit.load(SeqCst)).then(|| RunReport {
            attempt_id: self.id.clone(),
            outcome: if self.control.cancelled.load(SeqCst) {
                TransportOutcome::Cancelled
            } else {
                TransportOutcome::CoreError
            },
            task_ids: vec![],
            callbacks: "fixture-callbacks.jsonl".into(),
            callback_count: 0,
            enhanced_screenshot: true,
        })
    }
    fn failure(&self) -> bool {
        false
    }
    fn terminate(&mut self) -> Result<()> {
        Ok(())
    }
}

struct Fixture {
    clock: AtomicI64,
    daily_preparations: Mutex<Vec<String>>,
    control: Arc<Control>,
    observed_index: AtomicBool,
    daily_starts: AtomicUsize,
}

fn prepared(profile: &str, emulator: &str, spec: Option<RunSpec>) -> Prepared {
    Prepared {
        binding: Binding {
            activity_lifetimes: vec![],
            profile: profile.into(),
            emulator_name: emulator.into(),
            dependencies: vec![],
            business_manifest: vec![],
            activity_scope: vec![],
            diagnostics: vec![],
            asset_dependencies: vec![],
            executor_request: None,
            spec,
        },
        pins: vec![],
        asset_pins: vec![],
        initial_report: None,
    }
}

fn observed(root: &Path) -> RunSpec {
    RunSpec {
        attempt_id: "fixture".into(),
        library: "fixture.dll".into(),
        expected_core_version: "fixture".into(),
        resources: vec![],
        work_dir: root.join("work"),
        callbacks: root.join("callbacks.jsonl"),
        transport: planner_runtime::device::CoreTransport::mumu12(
            root.ancestors().nth(2).unwrap(),
            0,
        ),
        adb: "fixture-adb.exe".into(),
        address: "127.0.0.1:5555".into(),
        touch_mode: "MiniTouch".into(),
        client_type: "Official".into(),
        tasks: vec![],
        core: Default::default(),
        ocr: Default::default(),
        instance_options: Default::default(),
        execution_timeout_seconds: 60,
    }
}

impl Runtime for Fixture {
    fn now(&self) -> i64 {
        self.clock.load(SeqCst)
    }
    fn daily_available(&self) -> bool {
        true
    }
    fn emulators(&self, _: &Snapshot) -> Result<Value> {
        Ok(json!([]))
    }
    fn prepare_daily(
        &self,
        request: &DailyRequest,
        _: &Snapshot,
        root: &Path,
        _: &Cancellation,
    ) -> std::result::Result<Prepared, DailyFailure> {
        self.daily_preparations
            .lock()
            .unwrap()
            .push(request.occurrence.profile.clone());
        if self.observed_index.load(SeqCst) {
            return Ok(prepared(
                &request.occurrence.profile,
                "serial",
                Some(observed(root)),
            ));
        }
        Err(DailyFailure {
            kind: FailureKind::NotRunning,
        })
    }
    fn prepare(
        &self,
        _: &str,
        execution: &Execution,
        _: &Snapshot,
        root: &Path,
        _: &Cancellation,
    ) -> Result<Prepared> {
        Ok(prepared(
            &execution.profile,
            execution.emulator.as_deref().unwrap(),
            self.observed_index.load(SeqCst).then(|| observed(root)),
        ))
    }
    fn start(&self, prepared: &Prepared, root: &Path) -> Result<Box<dyn ManagedWorker>> {
        if self.observed_index.load(SeqCst) && prepared.binding.emulator_name == "serial" {
            self.daily_starts.fetch_add(1, SeqCst);
            return Err("fixture does not start a daily worker".into());
        }
        self.control.spawned.store(true, SeqCst);
        Ok(Box::new(Worker {
            control: self.control.clone(),
            ready: false,
            id: root.file_name().unwrap().to_string_lossy().into_owned(),
        }))
    }
}

fn call(handle: &Handle, method: &str, params: Value) -> Value {
    handle
        .call(Request {
            request_id: "fixture".into(),
            method: method.into(),
            params,
        })
        .unwrap()
}

fn wait(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while !condition() {
        assert!(Instant::now() < deadline, "condition did not become true");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn setup(root: &Path) -> (actor::Running, Arc<Fixture>, i64) {
    let config = root.join("config.toml");
    let docs = Documents {
        daemon: format!(
            "{}\n[[planning.queues]]\nid='serial'\naccounts=['a','b']\nrounds=1\n[[planning.schedules]]\nid='morning'\nenabled=true\nqueue='serial'\nemulator='serial'\ntimes=['04:00']\nmembers=[{{account='a',scheme='daily'}},{{account='b',scheme='daily'}}]\n",
            planner_core::config::workspace::DEFAULT_CONFIG
        ),
        accounts: ["a", "b"]
            .into_iter()
            .map(|name| {
                (
                    name.into(),
                    format!(
                        "name='{name}'\nenabled=true\n[[schemes]]\nid='daily'\ntasks=['rewards']\n"
                    ),
                )
            })
            .collect(),
    };
    publish_source(&config, &docs.encode().unwrap(), None).unwrap();
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-01T03:59:00+08:00")
        .unwrap()
        .timestamp();
    let fixture = Arc::new(Fixture {
        clock: AtomicI64::new(now),
        daily_preparations: Mutex::default(),
        control: Arc::default(),
        observed_index: AtomicBool::new(false),
        daily_starts: AtomicUsize::new(0),
    });
    (launch(root, fixture.clone()), fixture, now)
}

fn launch(root: &Path, fixture: Arc<Fixture>) -> actor::Running {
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
            pid: 1,
            started_at: "fixture".into(),
            generation: "0".repeat(64),
        },
        fixture,
        None,
    )
    .unwrap()
}

fn start(handle: &Handle) -> Value {
    call(handle, "execution.run", json!({"profile":"b","emulator":"serial","yield_to_schedule":true,"idempotency_key":"temporary", "tasks":[{"name":"Award","params":{}}]}))["operation_id"].clone()
}

#[test]
fn physical_handoff_survives_an_emulator_rename() {
    let root = tempfile::tempdir().unwrap();
    let (actor, fixture, now) = setup(root.path());
    fixture.observed_index.store(true, SeqCst);
    let id = call(&actor.handle, "execution.run", json!({"profile":"b","emulator":"previous-name","yield_to_schedule":true,"idempotency_key":"renamed-emulator", "tasks":[{"name":"Award","params":{}}]}))["operation_id"].clone();
    wait(|| {
        call(&actor.handle, "operation.get", json!({"operation_id":id}))["status"] == "running"
    });
    fixture.clock.store(now + 60, SeqCst);
    wait(|| {
        call(&actor.handle, "daemon.status", json!({}));
        fixture.control.cancelled.load(SeqCst)
    });
    assert_eq!(*fixture.daily_preparations.lock().unwrap(), ["a"]);
    assert_eq!(fixture.daily_starts.load(SeqCst), 0);
    fixture.control.exit.store(true, SeqCst);
    wait(|| {
        call(&actor.handle, "daemon.status", json!({}));
        fixture.daily_starts.load(SeqCst) > 0
    });
    let result = call(&actor.handle, "operation.get", json!({"operation_id":id}));
    assert_eq!(result["result"]["yielded_to_schedule"], "morning");
    call(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}

#[test]
fn a_due_schedule_prevents_concurrent_ready_from_starting_core() {
    let root = tempfile::tempdir().unwrap();
    let (actor, fixture, now) = setup(root.path());
    fixture.control.hold_ready.store(true, SeqCst);
    let id = start(&actor.handle);
    wait(|| fixture.control.spawned.load(SeqCst));
    fixture.clock.store(now + 60, SeqCst);
    fixture.control.hold_ready.store(false, SeqCst);
    wait(|| {
        call(&actor.handle, "daemon.status", json!({}));
        fixture.control.cancelled.load(SeqCst)
    });
    assert_eq!(fixture.control.started.load(SeqCst), 0);
    fixture.control.exit.store(true, SeqCst);
    wait(|| {
        call(&actor.handle, "operation.get", json!({"operation_id":id}))["status"] == "cancelled"
    });
    call(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}

#[test]
fn restart_preserves_a_recorded_handoff_and_does_not_restart_core() {
    let root = tempfile::tempdir().unwrap();
    let (actor, fixture, now) = setup(root.path());
    call(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
    let id = "interrupted-temporary";
    {
        let mut store = Store::open_workspace(&root.path().join("daemon")).unwrap();
        store.reserve_execution(id, planner_core::state::Request {
            action: "execution.run".into(), profile: Some("b".into()),
            idempotency_key: "interrupted".into(), config_revision: "fixture".into(),
            params: json!({"profile":"b", "emulator":"serial", "yield_to_schedule":true}),
            latest_start_at: None,
        }, now, json!({"profile":"b", "emulator_name":"serial", "dependencies":[], "spec":null, "yielded_to_schedule":"morning"})).unwrap();
    }
    let actor = launch(root.path(), fixture.clone());
    wait(|| {
        call(&actor.handle, "operation.get", json!({"operation_id":id}))["status"] == "cancelled"
    });
    let operation = call(&actor.handle, "operation.get", json!({"operation_id":id}));
    assert_eq!(operation["result"]["yielded_to_schedule"], "morning");
    assert!(operation["finished_at"].is_number());
    assert_eq!(fixture.control.started.load(SeqCst), 0);
    call(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}

#[test]
fn due_shared_queue_cancels_temporary_core_and_waits_for_actual_exit() {
    let root = tempfile::tempdir().unwrap();
    let (actor, fixture, now) = setup(root.path());
    assert!(!actor.handle.call(Request {
        request_id: "no-yield".into(), method: "execution.run".into(),
        params: json!({"profile":"b", "emulator":"serial", "idempotency_key":"invalid", "tasks":[{"name":"Award","params":{}}]}),
    }).is_ok());
    let id = start(&actor.handle);
    wait(|| {
        call(&actor.handle, "operation.get", json!({"operation_id":id}))["status"] == "running"
    });
    let events = actor.handle.subscribe(0).unwrap();
    fixture.clock.store(now + 60, SeqCst);
    wait(|| {
        call(&actor.handle, "daemon.status", json!({}));
        fixture.control.cancelled.load(SeqCst)
    });
    assert!(fixture.daily_preparations.lock().unwrap().is_empty());
    fixture.control.exit.store(true, SeqCst);
    wait(|| {
        call(&actor.handle, "operation.get", json!({"operation_id":id}))["status"] == "cancelled"
    });
    let result = call(&actor.handle, "operation.get", json!({"operation_id":id}));
    assert_eq!(result["result"]["yielded_to_schedule"], "morning");
    wait(|| {
        call(&actor.handle, "daemon.status", json!({}));
        *fixture.daily_preparations.lock().unwrap() == ["a", "b"]
    });
    assert_eq!(start(&actor.handle), id);
    assert_eq!(fixture.control.started.load(SeqCst), 1);
    assert!(
        !events.receiver.try_iter().any(
            |event| event.kind == "alert" && event.data["kind"] == "temporary_execution_failed"
        )
    );
    call(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}

#[test]
fn temporary_failure_notifies_once_and_does_not_retry() {
    for wrong_exit in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (actor, fixture, _) = setup(root.path());
        let events = actor.handle.subscribe(0).unwrap();
        let id = start(&actor.handle);
        wait(|| {
            call(&actor.handle, "operation.get", json!({"operation_id":id}))["status"] == "running"
        });
        fixture.control.wrong_exit.store(wrong_exit, SeqCst);
        fixture.control.exit.store(true, SeqCst);
        wait(|| {
            call(&actor.handle, "operation.get", json!({"operation_id":id}))["status"] == "failed"
        });
        assert_eq!(start(&actor.handle), id);
        let alerts: Vec<_> = events
            .receiver
            .try_iter()
            .filter(|event| {
                event.kind == "alert" && event.data["kind"] == "temporary_execution_failed"
            })
            .collect();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].data["operation_id"], id);
        assert_eq!(alerts[0].data["profile"], "b");
        assert_eq!(alerts[0].data["emulator"], "serial");
        assert_eq!(fixture.control.started.load(SeqCst), 1);
        call(&actor.handle, "daemon.stop", json!({}));
        assert_eq!(actor.join.join().unwrap(), 0);
    }
}
