use planner_core::{
    config::{Snapshot, publish_source, workspace::Documents},
    state::Store,
};
use planner_daemon::{
    Endpoint, Options, Result,
    actor::{self, Handle, Message},
    daily::{
        self, Business, BusinessReport, BusinessState, DailyFailure, DailyRequest, FailureKind,
        Occurrence, Source,
    },
    protocol::{Code, Reply, Request},
    runtime::{Binding, Execution, ManagedWorker, Prepared, Runtime},
};
use planner_runtime::{
    cancellation::Cancellation,
    core::{RunReport, RunSpec, TransportOutcome},
    worker::{Event, Wake},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct WorkerState {
    admitted: AtomicBool,
    cancelled: AtomicBool,
    result: Mutex<Option<BusinessState>>,
    wake: Mutex<Option<Wake>>,
}

impl WorkerState {
    fn complete(&self, result: BusinessState) {
        *self.result.lock().unwrap() = Some(result);
        let wake = self.wake.lock().unwrap().clone().unwrap();
        wake();
    }
}

struct Worker {
    attempt: String,
    task_ids: Vec<String>,
    pending_ready: bool,
    state: Arc<WorkerState>,
}

impl ManagedWorker for Worker {
    fn set_wake(&mut self, wake: Wake) {
        *self.state.wake.lock().unwrap() = Some(wake);
    }

    fn poll(&mut self) -> Result<Vec<Event>> {
        Ok(if std::mem::take(&mut self.pending_ready) {
            vec![Event::Ready]
        } else {
            vec![]
        })
    }

    fn admit(&mut self, allowed: bool) -> Result<()> {
        self.state.admitted.store(allowed, SeqCst);
        Ok(())
    }

    fn cancel(&mut self) -> Result<()> {
        self.state.cancelled.store(true, SeqCst);
        Ok(())
    }

    fn try_exit(&mut self) -> Result<Option<bool>> {
        Ok(self.state.result.lock().unwrap().map(|_| true))
    }

    fn report(&self) -> Option<RunReport> {
        let result = (*self.state.result.lock().unwrap())?;
        Some(RunReport {
            attempt_id: self.attempt.clone(),
            outcome: if self.state.cancelled.load(SeqCst) {
                TransportOutcome::Cancelled
            } else if result == BusinessState::Failed {
                TransportOutcome::CoreError
            } else {
                TransportOutcome::ChainsCompleted
            },
            task_ids: vec![],
            callbacks: "fixture-callbacks.jsonl".into(),
            callback_count: 0,
            enhanced_screenshot: false,
        })
    }

    fn business_report(&self) -> Option<BusinessReport> {
        let result = (*self.state.result.lock().unwrap())?;
        Some(BusinessReport {
            tasks: self
                .task_ids
                .iter()
                .map(|id| Business {
                    id: id.clone(),
                    status: result,
                    evidence: vec!["fixture:verified".into()],
                    retryable: false,
                    reason: None,
                })
                .collect(),
            cancelled: self.state.cancelled.load(SeqCst),
            recovery_required: false,
            orundum: None,
            outcome: None,
        })
    }

    fn failure(&self) -> bool {
        false
    }

    fn terminate(&mut self) -> Result<()> {
        self.state.complete(BusinessState::Unknown);
        Ok(())
    }
}

struct Fixture {
    clock: AtomicI64,
    preparations: Mutex<Vec<DailyRequest>>,
    workers: Mutex<BTreeMap<String, Arc<WorkerState>>>,
    alias_serial: AtomicBool,
    hold_temporary_preparation: AtomicBool,
    preparation_cancelled: AtomicBool,
}

impl Fixture {
    fn prepared(&self, predicate: impl Fn(&Occurrence) -> bool) -> Option<Occurrence> {
        self.preparations
            .lock()
            .unwrap()
            .iter()
            .find(|request| predicate(&request.occurrence))
            .map(|request| request.occurrence.clone())
    }

    fn wait_prepared(&self, predicate: impl Fn(&Occurrence) -> bool) -> Occurrence {
        wait(|| self.prepared(&predicate))
    }

    fn worker(&self, row: &Occurrence) -> Arc<WorkerState> {
        wait(|| {
            self.workers
                .lock()
                .unwrap()
                .get(row.attempt_id.as_ref().unwrap())
                .filter(|state| state.admitted.load(SeqCst))
                .cloned()
        })
    }

    fn complete(&self, row: &Occurrence, status: BusinessState) {
        self.worker(row).complete(status);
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
        cancel: &Cancellation,
    ) -> std::result::Result<Prepared, DailyFailure> {
        self.preparations.lock().unwrap().push(request.clone());
        let row = &request.occurrence;
        if row.source == Source::Temporary {
            let deadline = Instant::now() + Duration::from_secs(8);
            while self.hold_temporary_preparation.load(SeqCst) && Instant::now() < deadline {
                if cancel.is_cancelled() {
                    self.preparation_cancelled.store(true, SeqCst);
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        if cancel.is_cancelled() {
            return Err(DailyFailure {
                kind: FailureKind::Cancelled,
            });
        }
        let emulator = row.definition.profile.as_ref().unwrap().emulator_name();
        let instance_index = match emulator {
            "serial" => 0,
            "old-serial" if self.alias_serial.load(SeqCst) => 0,
            "old-serial" => 1,
            "queued" => 2,
            _ => 3,
        };
        Ok(Prepared {
            binding: Binding {
                profile: row.profile.clone(),
                emulator_name: emulator.into(),
                dependencies: vec![],
                activity_lifetimes: vec![],
                asset_dependencies: vec![],
                executor_request: None,
                business_manifest: vec![],
                activity_scope: vec![],
                diagnostics: vec![],
                spec: Some(RunSpec {
                    attempt_id: request.attempt_id.clone(),
                    library: "fixture.dll".into(),
                    expected_core_version: "fixture".into(),
                    resources: vec![],
                    work_dir: root.join("work"),
                    callbacks: root.join("callbacks.jsonl"),
                    transport: planner_runtime::device::CoreTransport::mumu12(
                        root.ancestors().nth(2).unwrap(),
                        instance_index,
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
                }),
            },
            pins: vec![],
            asset_pins: vec![],
            initial_report: None,
        })
    }

    fn prepare(
        &self,
        _: &str,
        _: &Execution,
        _: &Snapshot,
        _: &Path,
        _: &Cancellation,
    ) -> Result<Prepared> {
        Err("static execution is unavailable in this fixture".into())
    }

    fn start(&self, prepared: &Prepared, _: &Path) -> Result<Box<dyn ManagedWorker>> {
        let attempt = prepared.spec()?.attempt_id.clone();
        let task_ids = self
            .preparations
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.attempt_id == attempt)
            .unwrap()
            .occurrence
            .selected_ids
            .clone();
        let state = Arc::new(WorkerState::default());
        self.workers
            .lock()
            .unwrap()
            .insert(attempt.clone(), state.clone());
        Ok(Box::new(Worker {
            attempt,
            task_ids,
            pending_ready: true,
            state,
        }))
    }
}

fn wait<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(result) = poll() {
            return result;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fixture state"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn rpc(handle: &Handle, method: &str, params: Value) -> Reply {
    handle.call(Request {
        request_id: "fixture".into(),
        method: method.into(),
        params,
    })
}

fn call(handle: &Handle, method: &str, params: Value) -> Value {
    rpc(handle, method, params).unwrap_or_else(|error| panic!("{method}: {error:?}"))
}

fn id(value: &Value, field: &str) -> String {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("missing {field} in {value}"))
        .to_owned()
}

fn operation(handle: &Handle, id: &str) -> Value {
    call(handle, "operation.get", json!({"operation_id":id}))
}

fn terminal(handle: &Handle, id: &str, status: &str) -> Value {
    wait(|| {
        let view = operation(handle, id);
        (view["status"] == status).then_some(view)
    })
}

fn timestamp(hour: u32, minute: u32) -> i64 {
    use chrono::TimeZone;
    chrono_tz::Asia::Shanghai
        .with_ymd_and_hms(2026, 12, 1, hour, minute, 0)
        .unwrap()
        .timestamp()
}

struct Harness {
    root: tempfile::TempDir,
    runtime: Arc<Fixture>,
}

impl Harness {
    fn new() -> Self {
        Self::with_queue_emulator("queued")
    }

    fn with_queue_emulator(queue_emulator: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let documents = Documents {
            daemon: format!(
                "{}\n[[planning.queues]]\nid='team'\naccounts=['beta','gamma']\nrounds=1\n\
                 [[planning.schedules]]\nid='solo'\nenabled=true\nemulator='serial'\ntimes=['04:00','05:00']\n\
                 members=[{{account='alpha',scheme='daily'}}]\n\
                 [[planning.schedules]]\nid='group'\nenabled=true\nemulator='{queue_emulator}'\nqueue='team'\ntimes=['04:30','05:30']\n\
                 members=[{{account='beta',scheme='daily'}},{{account='gamma',scheme='daily'}}]\n",
                planner_core::config::workspace::DEFAULT_CONFIG,
            ),
            accounts: [
                ("alpha", "serial"),
                ("beta", "old-serial"),
                ("gamma", "queued"),
            ]
            .into_iter()
            .map(|(profile, emulator)| {
                (
                    profile.into(),
                    format!(
                        "name='{profile}'\nenabled=true\nemulator='{emulator}'\n\
                        [[schemes]]\nid='daily'\ntasks=['rewards']\n\
                        [[schemes]]\nid='alternate'\ntasks=['credit','fight']\n\
                        [schemes.fight]\nannihilation=false\nmedicine=4\noriginium=2\n"
                    ),
                )
            })
            .collect(),
        };
        publish_source(
            &root.path().join("config.toml"),
            &documents.encode().unwrap(),
            None,
        )
        .unwrap();
        Self {
            root,
            runtime: Arc::new(Fixture {
                clock: AtomicI64::new(timestamp(3, 59)),
                preparations: Mutex::default(),
                workers: Mutex::default(),
                alias_serial: AtomicBool::new(false),
                hold_temporary_preparation: AtomicBool::new(false),
                preparation_cancelled: AtomicBool::new(false),
            }),
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.root.path().join("daemon")
    }

    fn launch(&self) -> actor::Running {
        let running = actor::start_with_maintenance(
            Options {
                config: self.root.path().join("config.toml"),
                state_dir: self.state_dir(),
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
            self.runtime.clone(),
            None,
        )
        .unwrap();
        call(&running.handle, "daemon.status", json!({}));
        call(&running.handle, "daemon.status", json!({}));
        running
    }

    fn at(&self, handle: &Handle, hour: u32, minute: u32) {
        self.runtime.clock.store(timestamp(hour, minute), SeqCst);
        handle.sender.send(Message::Wake).unwrap();
    }

    fn store(&self) -> Store {
        Store::open_workspace(&self.state_dir()).unwrap()
    }

    fn periodic(&self, profile: &str, hour: u32, minute: u32) -> Occurrence {
        self.runtime.wait_prepared(|row| {
            row.source == Source::Periodic
                && row.profile == profile
                && row.scheduled_at == timestamp(hour, minute)
        })
    }

    fn for_operation(&self, operation: &str) -> Occurrence {
        self.runtime
            .wait_prepared(|row| row.operation_id.as_deref() == Some(operation))
    }
}

fn stop(running: actor::Running) {
    call(&running.handle, "daemon.stop", json!({}));
    assert_eq!(running.join.join().unwrap(), 0);
}

fn daily_run(profile: &str, key: &str) -> Value {
    json!({"profile":profile,"schedule_id":"daily","idempotency_key":key,"expires_at":timestamp(6,0)})
}

fn schedule_run(key: &str) -> Value {
    json!({"schedule_id":"group","idempotency_key":key,"expires_at":timestamp(6,0)})
}

#[test]
fn preemptible_daily_yields_during_preparation_or_execution_before_handoff() {
    for (preparing, alias) in [(true, false), (false, false), (false, true)] {
        let fixture = Harness::new();
        let actor = fixture.launch();
        let handle = &actor.handle;
        fixture
            .runtime
            .hold_temporary_preparation
            .store(preparing, SeqCst);
        fixture.runtime.alias_serial.store(alias, SeqCst);
        let profile = if alias { "beta" } else { "alpha" };
        let mut params = daily_run(profile, "can-yield");
        params["preemptible"] = json!(true);
        let operation_id = id(&call(handle, "daily.run", params), "operation_id");
        let temporary = fixture.for_operation(&operation_id);
        let worker = (!preparing).then(|| fixture.runtime.worker(&temporary));

        fixture.at(handle, 4, 0);
        wait(|| {
            let stopped = worker.as_ref().map_or_else(
                || fixture.runtime.preparation_cancelled.load(SeqCst),
                |worker| worker.cancelled.load(SeqCst),
            );
            stopped.then_some(())
        });
        let row = call(
            handle,
            "daily.get",
            json!({"profile":profile,"occurrence_id":temporary.id}),
        );
        assert_eq!(row["yielded_to_schedule"], "solo");
        assert_eq!(row["preemptible"], true);
        if alias {
            let due = fixture.periodic("alpha", 4, 0);
            assert!(
                !fixture
                    .runtime
                    .workers
                    .lock()
                    .unwrap()
                    .contains_key(due.attempt_id.as_ref().unwrap())
            );
        } else {
            assert!(
                fixture
                    .runtime
                    .prepared(|row| row.source == Source::Periodic)
                    .is_none()
            );
        }

        if let Some(worker) = worker {
            worker.complete(BusinessState::Completed);
        } else {
            fixture
                .runtime
                .hold_temporary_preparation
                .store(false, SeqCst);
        }
        let due = fixture.periodic("alpha", 4, 0);
        fixture.runtime.complete(&due, BusinessState::Completed);
        let cancelled = terminal(handle, &operation_id, "cancelled");
        assert_eq!(
            cancelled["result"]["reason"],
            "yielded to scheduled work: solo"
        );
        assert_eq!(cancelled["result"]["retry_number"], 0);
        if !preparing {
            assert_eq!(
                cancelled["result"]["business_results"][0]["status"],
                "completed"
            );
        }
        let events = call(handle, "event.list", json!({}));
        assert!(!events.to_string().contains("daily_failed"));
        stop(actor);
    }
}

#[test]
fn non_preemptible_daily_holds_the_emulator_until_exit_even_under_an_alias() {
    for alias in [false, true] {
        let fixture = Harness::new();
        let actor = fixture.launch();
        let handle = &actor.handle;
        fixture.runtime.alias_serial.store(alias, SeqCst);
        let mut params = daily_run(if alias { "beta" } else { "alpha" }, "exclusive");
        params["preemptible"] = json!(false);
        let operation_id = id(&call(handle, "daily.run", params), "operation_id");
        let temporary = fixture.for_operation(&operation_id);
        let worker = fixture.runtime.worker(&temporary);

        fixture.at(handle, 4, 0);
        let due = call(handle, "daily.status", json!({"profile":"alpha"}));
        assert!(due["occurrences"].as_array().unwrap().iter().any(|row| {
            row["source"] == "periodic"
                && (row["status"] == "pending" || row["status"] == "preparing")
        }));
        if alias {
            let due = fixture.periodic("alpha", 4, 0);
            assert!(
                !fixture
                    .runtime
                    .workers
                    .lock()
                    .unwrap()
                    .contains_key(due.attempt_id.as_ref().unwrap())
            );
        }
        assert!(!worker.cancelled.load(SeqCst));
        worker.complete(BusinessState::Completed);
        terminal(handle, &operation_id, "succeeded");
        let due = fixture.periodic("alpha", 4, 0);
        fixture.runtime.complete(&due, BusinessState::Completed);
        stop(actor);
    }
}

#[test]
fn queue_run_propagates_preemptibility_and_a_due_batch_gets_the_device() {
    let fixture = Harness::new();
    let actor = fixture.launch();
    let handle = &actor.handle;
    // Start after the standalone window has fired but before the first queue window.
    fixture.at(handle, 4, 29);
    let solo = fixture.periodic("alpha", 4, 0);
    fixture.runtime.complete(&solo, BusinessState::Completed);
    let batch = id(
        &call(
            handle,
            "queue.run",
            json!({
                "queue_id":"team","idempotency_key":"temporary-queue","expires_at":timestamp(6,0),"preemptible":true
            }),
        ),
        "operation_id",
    );
    let temporary = fixture
        .runtime
        .wait_prepared(|row| row.source == Source::Temporary && row.profile == "beta");
    assert!(temporary.preemptible);
    let worker = fixture.runtime.worker(&temporary);
    fixture.at(handle, 4, 30);
    wait(|| worker.cancelled.load(SeqCst).then_some(()));
    worker.complete(BusinessState::Completed);
    let beta = fixture.periodic("beta", 4, 30);
    fixture.runtime.complete(&beta, BusinessState::Completed);
    let gamma = fixture.periodic("gamma", 4, 30);
    fixture.runtime.complete(&gamma, BusinessState::Completed);
    let remaining = fixture
        .runtime
        .wait_prepared(|row| row.source == Source::Temporary && row.profile == "gamma");
    assert!(remaining.preemptible);
    fixture
        .runtime
        .complete(&remaining, BusinessState::Completed);
    let result = call(handle, "queue.get", json!({"batch_id":batch}));
    assert_eq!(result["members"][0]["status"], "cancelled");
    stop(actor);
}

#[test]
fn standalone_periodic_work_can_preempt_a_queue_member_on_the_same_device() {
    let fixture = Harness::with_queue_emulator("serial");
    let actor = fixture.launch();
    let handle = &actor.handle;
    let mut params = schedule_run("yielding-batch");
    params["preemptible"] = json!(true);
    let batch = id(&call(handle, "schedule.run", params), "operation_id");
    let member = fixture.runtime.wait_prepared(|row| {
        row.queue
            .as_ref()
            .is_some_and(|member| member.batch_id == batch)
    });
    let worker = fixture.runtime.worker(&member);
    fixture.at(handle, 4, 0);
    wait(|| worker.cancelled.load(SeqCst).then_some(()));
    worker.complete(BusinessState::Completed);
    let solo = fixture.periodic("alpha", 4, 0);
    fixture.runtime.complete(&solo, BusinessState::Completed);
    let gamma = fixture.runtime.wait_prepared(|row| row.profile == "gamma");
    fixture.runtime.complete(&gamma, BusinessState::Completed);
    let batch = call(handle, "queue.get", json!({"batch_id":batch}));
    assert_eq!(batch["members"][0]["yielded_to_schedule"], "solo");
    assert_eq!(batch["members"][0]["status"], "cancelled");
    assert_eq!(batch["members"][1]["preemptible"], true);
    stop(actor);
}

fn original_files(root: &Path) -> Vec<Vec<u8>> {
    [
        "config.toml",
        "profiles/alpha.toml",
        "profiles/beta.toml",
        "profiles/gamma.toml",
    ]
    .iter()
    .map(|name| fs::read(root.join(name)).unwrap())
    .collect()
}

fn task_types(row: &Occurrence) -> Vec<&str> {
    row.definition
        .schedule
        .tasks
        .iter()
        .map(|task| task.task_type.as_str())
        .collect()
}

#[test]
fn overrides_validate_replace_and_apply_once_per_standalone_or_queue_target() {
    let fixture = Harness::new();
    let files = original_files(fixture.root.path());
    let actor = fixture.launch();
    let handle = &actor.handle;

    for params in [
        json!({"schedule_id":"solo","tasks":["fight"]}),
        json!({"schedule_id":"solo","profile":"alpha","tasks":["unrecognized"]}),
        json!({"schedule_id":"solo","profile":"alpha","scheme":"missing"}),
        json!({"schedule_id":"solo","profile":"alpha","policy":{"fight":{"medicine":-7}}}),
        json!({"schedule_id":"group","profile":"alpha","tasks":["fight"]}),
        json!({"schedule_id":"group","expires_at":timestamp(3,59),"tasks":["fight"]}),
        json!({"schedule_id":"group"}),
    ] {
        assert_eq!(
            rpc(handle, "daily.override.set", params).unwrap_err().code,
            Code::InvalidRequest
        );
    }

    let first = call(
        handle,
        "daily.override.set",
        json!({
            "schedule_id":"solo","profile":"alpha","tasks":["recruit"]
        }),
    );
    let solo = call(
        handle,
        "daily.override.set",
        json!({
            "schedule_id":"daily","profile":"alpha","scheme":"alternate","tasks":["fight"],"policy":{"fight":{"medicine":7}}
        }),
    );
    assert_eq!(solo["override_id"], first["override_id"]);
    assert!(
        solo["override_id"]
            .as_str()
            .unwrap()
            .starts_with("profile:alpha:")
    );
    let queue = call(
        handle,
        "daily.override.set",
        json!({
            "schedule_id":"group","scheme":"alternate","policy":{"fight":{"medicine":9}}
        }),
    );
    assert_eq!(queue["override_id"], "schedule:group");
    let member = call(
        handle,
        "daily.override.set",
        json!({
            "schedule_id":"group","profile":"beta","tasks":["stronghold_protocol"],"policy":{"fight":{"medicine":0}}
        }),
    );
    assert_eq!(member["override_id"], "schedule:group:beta");
    let remove = call(
        handle,
        "daily.override.set",
        json!({
            "schedule_id":"group","profile":"gamma","tasks":["rewards"]
        }),
    );
    assert_eq!(
        call(
            handle,
            "daily.override.clear",
            json!({
                "schedule_id":"group","profile":"gamma"
            })
        )["override_id"],
        remove["override_id"]
    );
    assert_eq!(
        rpc(
            handle,
            "daily.override.clear",
            json!({"override_id":remove["override_id"]})
        )
        .unwrap_err()
        .code,
        Code::NotFound
    );
    assert_eq!(
        call(
            handle,
            "daily.override.list",
            json!({"schedule_id":"group"})
        )["overrides"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(handle, "daily.override.list", json!({"profile":"alpha"}))["overrides"],
        json!([solo])
    );

    fixture.at(handle, 4, 0);
    let first_solo = fixture.periodic("alpha", 4, 0);
    assert_eq!(
        first_solo.override_id.as_deref(),
        solo["override_id"].as_str()
    );
    assert_eq!(task_types(&first_solo), ["Fight"]);
    assert_eq!(
        first_solo.definition.schedule.tasks[0].params["medicine"],
        7
    );
    assert_eq!(first_solo.definition.schedule.tasks[0].params["stone"], 2);
    assert_eq!(
        call(handle, "daily.override.list", json!({"profile":"alpha"}))["overrides"],
        json!([])
    );
    fixture
        .runtime
        .complete(&first_solo, BusinessState::Completed);

    fixture.at(handle, 4, 30);
    let first_beta = fixture.periodic("beta", 4, 30);
    assert_eq!(
        first_beta.override_id.as_deref(),
        Some("schedule:group:beta")
    );
    assert_eq!(task_types(&first_beta), ["StrongholdProtocol"]);
    assert_eq!(
        call(handle, "daily.override.list", json!({}))["overrides"],
        json!([])
    );
    fixture
        .runtime
        .complete(&first_beta, BusinessState::Completed);
    let first_gamma = fixture.periodic("gamma", 4, 30);
    assert_eq!(first_gamma.override_id.as_deref(), Some("schedule:group"));
    assert_eq!(first_gamma.queue.as_ref().unwrap().scheme, "alternate");
    assert_eq!(task_types(&first_gamma), ["Mall", "Fight"]);
    assert_eq!(
        first_gamma.definition.schedule.tasks[1].params["medicine"],
        9
    );
    fixture
        .runtime
        .complete(&first_gamma, BusinessState::Completed);

    fixture.at(handle, 5, 0);
    let second_solo = fixture.periodic("alpha", 5, 0);
    assert_eq!(task_types(&second_solo), ["Award"]);
    assert!(second_solo.override_id.is_none());
    fixture
        .runtime
        .complete(&second_solo, BusinessState::Completed);
    fixture.at(handle, 5, 30);
    for profile in ["beta", "gamma"] {
        let next = fixture.periodic(profile, 5, 30);
        assert_eq!(task_types(&next), ["Award"]);
        assert!(next.override_id.is_none());
        fixture.runtime.complete(&next, BusinessState::Completed);
    }
    stop(actor);

    let store = fixture.store();
    assert!(store.facts("daily.override").unwrap().is_empty());
    for row in [first_solo, first_beta, first_gamma] {
        assert_eq!(
            daily::get(&store, &row.id).unwrap().unwrap().override_id,
            row.override_id
        );
    }
    assert_eq!(original_files(fixture.root.path()), files);
}

#[test]
fn postponed_occurrence_consumes_its_override_at_the_new_due_time() {
    let fixture = Harness::new();
    let actor = fixture.launch();
    let handle = &actor.handle;
    let next = call(handle, "daily.next", json!({"profile":"alpha"}));
    let row = &next["occurrences"][0];
    call(
        handle,
        "daily.postpone",
        json!({
            "profile":"alpha","idempotency_key":"later","occurrence_id":row["occurrence_id"],
            "expected_revision":next["revision"],"expected_state_version":row["state_version"],"not_before":timestamp(4,15)
        }),
    );
    let item = call(
        handle,
        "daily.override.set",
        json!({"schedule_id":"solo","profile":"alpha","tasks":["recruit"]}),
    );
    fixture.at(handle, 4, 0);
    assert_eq!(
        call(handle, "daily.override.list", json!({}))["overrides"],
        json!([item])
    );
    fixture.at(handle, 4, 15);
    let postponed = fixture.periodic("alpha", 4, 0);
    assert_eq!(postponed.id, id(row, "occurrence_id"));
    assert_eq!(postponed.due_at, timestamp(4, 15));
    assert_eq!(task_types(&postponed), ["Recruit"]);
    assert_eq!(
        call(handle, "daily.override.list", json!({}))["overrides"],
        json!([])
    );
    fixture
        .runtime
        .complete(&postponed, BusinessState::Completed);
    stop(actor);
}

#[test]
fn profile_edits_move_or_remove_owned_overrides() {
    let fixture = Harness::new();
    let actor = fixture.launch();
    call(
        &actor.handle,
        "daily.override.set",
        json!({
            "schedule_id":"group","profile":"beta","tasks":["recruit"],
        }),
    );
    call(
        &actor.handle,
        "daily.override.set",
        json!({
            "schedule_id":"group","profile":"gamma","tasks":["credit"],
        }),
    );
    stop(actor);

    let config = fixture.root.path().join("config.toml");
    let snapshot = Snapshot::load(&config).unwrap();
    let mut documents = Documents::decode(&snapshot.content).unwrap();
    let account = documents.accounts.remove("beta").unwrap();
    documents.accounts.insert(
        "renamed".into(),
        account.replace("name='beta'", "name='renamed'"),
    );
    let mut planning = documents.planning().unwrap();
    planning.edit_account("beta", Some("renamed"));
    documents.set_planning(&planning).unwrap();
    let mut store = fixture.store();
    let snapshot = store
        .edit_profile(
            &config,
            &documents.encode().unwrap(),
            &snapshot.revision,
            "beta",
            Some("renamed"),
        )
        .unwrap();
    assert!(
        store
            .fact("daily.override", "schedule:group:beta")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .fact("daily.override", "schedule:group:renamed")
            .unwrap()
            .unwrap()
            .value["profile"],
        "renamed"
    );

    documents.accounts.remove("gamma");
    planning.edit_account("gamma", None);
    documents.set_planning(&planning).unwrap();
    store
        .edit_profile(
            &config,
            &documents.encode().unwrap(),
            &snapshot.revision,
            "gamma",
            None,
        )
        .unwrap();
    assert_eq!(store.facts("daily.override").unwrap().len(), 1);
    drop(store);

    let actor = fixture.launch();
    fixture.at(&actor.handle, 4, 30);
    let solo = fixture.periodic("alpha", 4, 0);
    let row = fixture.periodic("renamed", 4, 30);
    assert_eq!(row.override_id.as_deref(), Some("schedule:group:renamed"));
    assert_eq!(task_types(&row), ["Recruit"]);
    fixture.runtime.complete(&solo, BusinessState::Completed);
    fixture.runtime.complete(&row, BusinessState::Completed);
    stop(actor);
}

#[test]
fn schedule_follows_an_occurrence_and_daily_follows_the_whole_active_batch() {
    let fixture = Harness::new();
    let actor = fixture.launch();
    let handle = &actor.handle;
    let first_operation = id(
        &call(handle, "daily.run", daily_run("alpha", "first")),
        "operation_id",
    );
    let first = fixture.for_operation(&first_operation);
    fixture.runtime.worker(&first);

    let mut queue_params = schedule_run("queued-after");
    queue_params["preemptible"] = json!(true);
    queue_params["after"] = json!({"occurrence_id":first.id,"condition":"any_terminal"});
    let queue = call(handle, "schedule.run", queue_params.clone());
    let queue_followup = id(&queue, "followup_id");
    assert_eq!(queue["bound"]["occurrence_id"], first.id);
    assert_eq!(queue["queued_after"], true);
    assert_eq!(operation(handle, &queue_followup)["status"], "queued");
    assert_eq!(call(handle, "schedule.run", queue_params.clone()), queue);
    queue_params["preemptible"] = json!(false);
    assert_eq!(
        rpc(handle, "schedule.run", queue_params).unwrap_err().code,
        Code::Conflict
    );

    fixture.runtime.complete(&first, BusinessState::Failed);
    let beta = fixture
        .runtime
        .wait_prepared(|row| row.queue.is_some() && row.profile == "beta");
    let queue_result = terminal(handle, &queue_followup, "succeeded");
    assert_eq!(queue_result["result"]["triggered"], true);
    let batch = id(&queue_result["result"], "batch_id");
    assert_eq!(beta.queue.as_ref().unwrap().batch_id, batch);
    assert!(beta.preemptible);
    fixture.runtime.worker(&beta);

    let mut after = daily_run("alpha", "after-batch");
    after["after"] = json!({"schedule_id":"group","profile":"beta","condition":"succeeded"});
    let daily = call(handle, "daily.run", after);
    let daily_followup = id(&daily, "followup_id");
    assert_eq!(daily["bound"]["batch_id"], batch);
    let mut explicit = daily_run("alpha", "explicit-batch");
    explicit["after"] = json!({"batch_id":batch,"condition":"succeeded"});
    let explicit = call(handle, "daily.run", explicit);
    assert_eq!(explicit["bound"]["batch_id"], batch);
    call(
        handle,
        "daily.followup.cancel",
        json!({"operation_id":explicit["operation_id"]}),
    );

    fixture.runtime.complete(&beta, BusinessState::Completed);
    let gamma = fixture.runtime.wait_prepared(|row| {
        row.queue
            .as_ref()
            .is_some_and(|member| member.batch_id == batch)
            && row.profile == "gamma"
    });
    assert!(gamma.preemptible);
    assert_eq!(operation(handle, &daily_followup)["status"], "queued");
    fixture.runtime.complete(&gamma, BusinessState::Completed);
    let last = fixture
        .runtime
        .wait_prepared(|row| row.profile == "alpha" && row.id != first.id);
    let triggered = terminal(handle, &daily_followup, "succeeded");
    let child = id(&triggered["result"], "triggered_operation_id");
    assert_eq!(last.operation_id.as_deref(), Some(child.as_str()));
    assert_eq!(triggered["result"]["occurrence_id"], last.id);
    fixture.runtime.complete(&last, BusinessState::Completed);
    assert_eq!(
        call(handle, "daily.followup.list", json!({}))["followups"],
        json!([])
    );
    stop(actor);
}

#[test]
fn armed_followup_survives_restart_and_succeeded_condition_rejects_failure() {
    let fixture = Harness::new();
    let actor = fixture.launch();
    let handle = &actor.handle;
    let mut params = daily_run("beta", "arm");
    params.as_object_mut().unwrap().remove("schedule_id");
    params["inline"] = json!({"id":"after-solo","tasks":["clearance"]});
    params["preemptible"] = json!(true);
    params["after"] = json!({"schedule_id":"solo","profile":"alpha"});
    let accepted = call(handle, "daily.run", params.clone());
    let followup_id = id(&accepted, "followup_id");
    assert!(accepted["bound"].is_null());
    let mut success = daily_run("gamma", "succeeded-only");
    success["after"] = json!({"schedule_id":"solo","condition":"succeeded"});
    let success_id = id(&call(handle, "daily.run", success), "followup_id");
    let listed = call(handle, "daily.followup.list", json!({"profile":"beta"}));
    assert_eq!(listed["followups"].as_array().unwrap().len(), 1);
    assert_eq!(listed["followups"][0]["followup_id"], followup_id);
    stop(actor);

    {
        let store = fixture.store();
        assert_eq!(store.facts("daily.followup").unwrap().len(), 2);
        assert!(daily::rows(&store).unwrap().is_empty());
    }
    let restarted = fixture.launch();
    let handle = &restarted.handle;
    assert_eq!(call(handle, "daily.run", params), accepted);
    fixture.at(handle, 4, 0);
    let first = fixture.periodic("alpha", 4, 0);
    assert_eq!(
        call(handle, "daily.followup.list", json!({"profile":"beta"}))["followups"][0]["bound"]["occurrence_id"],
        first.id
    );
    fixture.runtime.complete(&first, BusinessState::Failed);
    let cancelled = terminal(handle, &success_id, "cancelled");
    assert_eq!(cancelled["result"]["triggered"], false);
    assert_eq!(
        cancelled["result"]["reason"],
        "prerequisite did not succeed"
    );
    let triggered = terminal(handle, &followup_id, "succeeded");
    let second = fixture.for_operation(&id(&triggered["result"], "triggered_operation_id"));
    assert_eq!(task_types(&second), ["Clearance"]);
    assert!(second.preemptible);
    fixture.runtime.complete(&second, BusinessState::Completed);
    stop(restarted);

    let store = fixture.store();
    assert!(store.facts("daily.followup").unwrap().is_empty());
    assert_eq!(daily::rows(&store).unwrap().len(), 2);
}

#[test]
fn armed_followup_can_bind_to_a_skipped_occurrence_before_it_is_archived() {
    let fixture = Harness::new();
    let actor = fixture.launch();
    let handle = &actor.handle;
    let mut params = daily_run("beta", "after-skip");
    params["after"] = json!({"schedule_id":"solo"});
    let accepted = call(handle, "daily.run", params);
    assert!(accepted["bound"].is_null());
    let next = call(handle, "daily.next", json!({"profile":"alpha"}));
    let row = &next["occurrences"][0];
    call(
        handle,
        "daily.skip",
        json!({
            "profile":"alpha","idempotency_key":"skip-prerequisite","occurrence_id":row["occurrence_id"],
            "expected_revision":next["revision"],"expected_state_version":row["state_version"]
        }),
    );

    let child = fixture.runtime.wait_prepared(|row| row.profile == "beta");
    let triggered = terminal(handle, &id(&accepted, "operation_id"), "succeeded");
    assert_eq!(triggered["result"]["occurrence_id"], child.id);
    assert_eq!(
        triggered["result"]["bound"]["occurrence_id"],
        row["occurrence_id"]
    );
    fixture.runtime.complete(&child, BusinessState::Completed);
    stop(actor);
}

#[test]
fn queued_followup_and_override_deadlines_wake_the_scheduler() {
    let fixture = Harness::new();
    let actor = fixture.launch();
    let start = timestamp(3, 59);
    let mut followup = daily_run("beta", "wake-on-expiry");
    followup["after"] = json!({"schedule_id":"solo"});
    followup["expires_at"] = json!(start + 10);
    call(&actor.handle, "daily.run", followup);
    call(
        &actor.handle,
        "daily.override.set",
        json!({
            "schedule_id":"solo","profile":"alpha","tasks":["recruit"],"expires_at":start+20,
        }),
    );
    stop(actor);

    let store = fixture.store();
    let snapshot = Snapshot::load(&fixture.root.path().join("config.toml")).unwrap();
    assert_eq!(
        daily::next_wake(&store, Some(&snapshot), start).unwrap(),
        Some(start + 10)
    );
    assert_eq!(
        daily::next_wake(&store, Some(&snapshot), start + 10).unwrap(),
        Some(start + 20)
    );
    assert_eq!(
        daily::next_wake(&store, Some(&snapshot), start + 20).unwrap(),
        Some(timestamp(4, 0))
    );
}

#[test]
fn followup_control_validates_cancels_and_expires_queued_actions() {
    let fixture = Harness::new();
    let actor = fixture.launch();
    let handle = &actor.handle;

    for (after, expected) in [
        (json!({}), Code::InvalidRequest),
        (
            json!({"occurrence_id":"missing","schedule_id":"solo"}),
            Code::InvalidRequest,
        ),
        (json!({"occurrence_id":"missing"}), Code::NotFound),
        (json!({"batch_id":"missing"}), Code::NotFound),
        (json!({"schedule_id":"missing"}), Code::NotFound),
    ] {
        let mut params = daily_run("beta", "invalid");
        params["after"] = after;
        assert_eq!(rpc(handle, "daily.run", params).unwrap_err().code, expected);
    }
    let after = json!({"schedule_id":"solo"});
    let mut invalid_inline = daily_run("beta", "invalid-inline");
    invalid_inline
        .as_object_mut()
        .unwrap()
        .remove("schedule_id");
    invalid_inline["inline"] = json!({"id":"invalid","tasks":["unrecognized"]});
    invalid_inline["after"] = after.clone();
    assert_eq!(
        rpc(handle, "daily.run", invalid_inline).unwrap_err().code,
        Code::InvalidRequest
    );
    let retry = json!({"profile":"alpha","idempotency_key":"retry","expires_at":timestamp(6,0),"after":after});
    assert_eq!(
        rpc(handle, "daily.retry", retry).unwrap_err().code,
        Code::InvalidRequest
    );
    let retry = json!({"profile":"alpha","idempotency_key":"retry","expires_at":timestamp(6,0),"preemptible":true});
    assert_eq!(
        rpc(handle, "daily.retry", retry).unwrap_err().code,
        Code::InvalidRequest
    );

    let mut scheduled = schedule_run("schedule-cancel");
    scheduled["after"] = after.clone();
    let scheduled_id = id(&call(handle, "schedule.run", scheduled), "operation_id");
    let cancelled = call(
        handle,
        "daily.followup.cancel",
        json!({"followup_id":scheduled_id}),
    );
    assert_eq!(cancelled["cancelled"], true);
    assert_eq!(operation(handle, &scheduled_id)["status"], "cancelled");
    let mut daily = daily_run("beta", "operation-cancel");
    daily["after"] = after.clone();
    let daily_id = id(&call(handle, "daily.run", daily), "operation_id");
    assert_eq!(
        call(handle, "operation.cancel", json!({"operation_id":daily_id}))["status"],
        "cancelled"
    );

    let expires_at = timestamp(3, 59) + 30;
    let mut params = daily_run("beta", "expires");
    params["after"] = after;
    params["expires_at"] = json!(expires_at);
    let expiring = id(&call(handle, "daily.run", params), "operation_id");
    call(
        handle,
        "daily.override.set",
        json!({
            "schedule_id":"solo","profile":"alpha","tasks":["recruit"],"expires_at":expires_at
        }),
    );
    fixture.runtime.clock.store(expires_at, SeqCst);
    handle.sender.send(Message::Wake).unwrap();
    let expired = terminal(handle, &expiring, "failed");
    assert_eq!(
        expired["result"]["reason"],
        "follow-up execution window expired"
    );
    assert_eq!(
        call(handle, "daily.followup.list", json!({}))["followups"],
        json!([])
    );
    assert_eq!(
        call(handle, "daily.override.list", json!({}))["overrides"],
        json!([])
    );
    stop(actor);

    let store = fixture.store();
    assert!(store.facts("daily.followup").unwrap().is_empty());
    assert!(store.facts("daily.override").unwrap().is_empty());
    assert!(daily::rows(&store).unwrap().is_empty());
}
