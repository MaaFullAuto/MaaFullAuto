#![cfg(windows)]
mod support;
use planner_core::{
    config::{Snapshot, workspace::Documents},
    state::{Status, Store},
};
use planner_daemon::{
    daily::{self, Business, BusinessReport, BusinessState, Phase},
    runtime::Binding,
};
use planner_runtime::cancellation::Cancellation;
use serde_json::{Value, json};
use std::{fs, path::Path};
fn config(root: &Path) -> Snapshot {
    parse(root, &current_documents("tasks=['rewards','fight']"))
}

fn parse(root: &Path, documents: &Documents) -> Snapshot {
    Snapshot::parse(&documents.encode().unwrap(), &root.join("config.toml")).unwrap()
}

fn expert_config(root: &Path, tasks: &str) -> Snapshot {
    let profiles = root.join("profiles");
    fs::create_dir(&profiles).unwrap();
    for name in ["normal", "three_gold", "orundum", "sell_only"] {
        fs::write(profiles.join(format!("{name}.json")), "{}").unwrap();
    }
    let scheme = format!(
        "tasks={tasks}\n[schemes.infrast.plans]\nnormal='normal.json'\nthree_gold='three_gold.json'\norundum='orundum.json'\nsell_only='sell_only.json'\n"
    );
    parse(root, &current_documents(&scheme))
}
fn timestamp(hour: u32) -> i64 {
    use chrono::TimeZone;
    chrono_tz::Asia::Shanghai
        .with_ymd_and_hms(2026, 11, 14, hour, 0, 0)
        .unwrap()
        .timestamp()
}
fn control(
    store: &mut Store,
    snapshot: &Snapshot,
    root: &Path,
    method: &str,
    params: Value,
    now: i64,
) -> Value {
    daily::control(
        store,
        snapshot,
        &root.join("config.toml"),
        root,
        method,
        params,
        now,
        false,
        true,
    )
    .unwrap()
}
fn reservation(store: &mut Store, snapshot: &Snapshot, root: &Path, now: i64) -> daily::Occurrence {
    control(
        store,
        snapshot,
        root,
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"run","schedule_id":"daily","expires_at":now+10000,"not_before":now+10}),
        now,
    );
    daily::rows(store).unwrap().remove(0)
}
fn begin(
    store: &mut Store,
    row: &daily::Occurrence,
    root: &Path,
    id: &str,
    now: i64,
) -> daily::DailyRequest {
    daily::begin(
        store,
        row,
        id,
        &Binding {
            activity_lifetimes: vec![],
            asset_dependencies: Vec::new(),
            executor_request: None,
            business_manifest: Vec::new(),
            activity_scope: Vec::new(),
            diagnostics: Vec::new(),
            profile: "fixture".into(),
            emulator_name: "fixture".into(),
            dependencies: vec![],
            spec: None,
        },
        &root.join(id),
        now,
    )
    .unwrap()
}
fn report(first: BusinessState, second: BusinessState) -> BusinessReport {
    BusinessReport {
        tasks: vec![
            Business {
                id: "task:0".into(),
                status: first,
                evidence: vec!["callback:0".into()],
                retryable: true,
                reason: Some("fixture business evidence".into()),
            },
            Business {
                id: "task:1".into(),
                status: second,
                evidence: vec!["callback:1".into()],
                retryable: true,
                reason: Some("fixture business evidence".into()),
            },
        ],
        cancelled: false,
        recovery_required: false,
        orundum: None,
        outcome: None,
    }
}
#[test]
fn pure_queries_do_not_claim_or_move_cursor_and_delayed_tick_keeps_latest_window() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    let first = daily::query(
        &store,
        Some(&snapshot),
        "daily.next",
        json!({"profile":"fixture"}),
        now,
    )
    .unwrap();
    assert!(store.facts("daily.cursor").unwrap().is_empty());
    assert!(daily::rows(&store).unwrap().is_empty());
    assert_eq!(
        first,
        daily::query(
            &store,
            Some(&snapshot),
            "daily.next",
            json!({"profile":"fixture"}),
            now
        )
        .unwrap()
    );
    daily::advance(&mut store, Some(&snapshot), now).unwrap();
    daily::advance(&mut store, Some(&snapshot), timestamp(12) + 5).unwrap();
    daily::advance(&mut store, Some(&snapshot), timestamp(12) + 5).unwrap();
    let rows = daily::rows(&store).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter()
            .filter(|row| row.scheduled_at == timestamp(12))
            .count(),
        1
    );
    daily::due(&mut store, Some(&snapshot), timestamp(12) + 5, false, false).unwrap();
    assert_eq!(
        daily::rows(&store)
            .unwrap()
            .iter()
            .filter(|row| row.phase == Phase::Expired)
            .count(),
        1
    );
}
#[test]
fn postpone_uses_original_identity_strict_window_and_revision_never_rebinds() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    let row = daily::candidates(&store, &snapshot, "fixture", now)
        .unwrap()
        .remove(0);
    let params = json!({"profile":"fixture","idempotency_key":"postpone","occurrence_id":row.id,"expected_revision":snapshot.revision,"expected_state_version":0,"not_before":row.expires_at});
    assert!(
        daily::control(
            &mut store,
            &snapshot,
            &root.path().join("config.toml"),
            root.path(),
            "daily.postpone",
            params.clone(),
            now,
            false,
            true
        )
        .is_err()
    );
    let mut valid = params;
    valid["not_before"] = json!(now + 60);
    control(
        &mut store,
        &snapshot,
        root.path(),
        "daily.postpone",
        valid.clone(),
        now,
    );
    let moved = daily::get(&store, &row.id).unwrap().unwrap();
    assert_eq!(moved.scheduled_at, now);
    assert_eq!(moved.due_at, now + 60);
    assert_eq!(moved.expires_at, row.expires_at);
    let mut updated = current_documents("tasks=['rewards','fight']");
    updated.daemon.push_str("# revision\n");
    let newer = parse(root.path(), &updated);
    assert_eq!(
        control(
            &mut store,
            &newer,
            root.path(),
            "daily.postpone",
            valid,
            now
        )["accepted"],
        true
    );
    daily::advance(&mut store, Some(&newer), now).unwrap();
    assert_eq!(
        daily::get(&store, &row.id).unwrap().unwrap().phase,
        Phase::Cancelled
    );
}
#[test]
fn future_reservation_survives_restart_pause_and_drain_but_active_cancel_retains_ownership() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    let row = reservation(&mut store, &snapshot, root.path(), now);
    control(
        &mut store,
        &snapshot,
        root.path(),
        "daily.pause",
        json!({"profile":"fixture","idempotency_key":"pause","paused":true}),
        now,
    );
    assert!(
        daily::due(&mut store, Some(&snapshot), now + 10, true, false)
            .unwrap()
            .is_empty()
    );
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    daily::recover(&mut store, now + 10).unwrap();
    assert_eq!(daily::rows(&store).unwrap()[0].phase, Phase::Pending);
    let ready = daily::due(&mut store, Some(&snapshot), now + 10, false, false).unwrap();
    assert_eq!(ready.len(), 1);
    begin(&mut store, &row, root.path(), "attempt", now + 10);
    daily::cancel(&mut store, row.operation_id.as_ref().unwrap(), now + 11).unwrap();
    assert_eq!(
        store.get("attempt").unwrap().unwrap().status,
        Status::Preparing
    );
    assert!(store.fact("execution", "attempt").unwrap().is_some());
    assert!(!daily::dispatched(&mut store, &row.id, "attempt", now + 11, Some(&snapshot)).unwrap());
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    daily::recover(&mut store, now + 12).unwrap();
    assert_eq!(
        daily::get(&store, &row.id).unwrap().unwrap().phase,
        Phase::RecoveryRequired
    );
    assert!(store.fact("execution", "attempt").unwrap().is_some());
}
#[test]
fn retries_keep_successes_and_original_order_and_record_injected_lifecycle_times() {
    for final_attempt_succeeds in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let snapshot = config(root.path());
        let mut store = Store::open(root.path()).unwrap();

        let now = timestamp(7);
        let row = reservation(&mut store, &snapshot, root.path(), now);
        let mut at = now + 10;
        for number in 0..4 {
            let id = format!("attempt-{number}");
            let current = daily::get(&store, &row.id).unwrap().unwrap();
            let request = begin(&mut store, &current, root.path(), &id, at);
            assert_eq!(request.occurrence.retry_number, number);
            daily::dispatched(&mut store, &row.id, &id, at + 1, Some(&snapshot)).unwrap();
            let succeeded = number == 3 && final_attempt_succeeds;
            let report = if number == 0 {
                report(BusinessState::Completed, BusinessState::Failed)
            } else {
                BusinessReport {
                    tasks: vec![Business {
                        id: "task:1".into(),
                        status: if succeeded {
                            BusinessState::Completed
                        } else {
                            BusinessState::Failed
                        },
                        evidence: vec![format!("callback:{number}")],
                        retryable: true,
                        reason: Some("fixture business evidence".into()),
                    }],
                    cancelled: false,
                    recovery_required: false,
                    orundum: None,
                    outcome: None,
                }
            };
            let phase = daily::finished(&mut store, &row.id, &id, &report, None, at + 2).unwrap();
            let receipt = store.fact("maintenance.exemption", "latest").unwrap();
            assert_eq!(
                receipt.map(|fact| fact.value["finished_at"].clone()),
                succeeded.then(|| json!(at + 2))
            );
            let updated = daily::get(&store, &row.id).unwrap().unwrap();
            assert_eq!(updated.business[0].status, BusinessState::Completed);
            let view = store
                .operation_view(&store.get(&id).unwrap().unwrap())
                .unwrap();
            assert_eq!(view["created_at"], at);
            assert_eq!(view["started_at"], at + 1);
            assert_eq!(view["finished_at"], at + 2);
            if number < 3 {
                assert_eq!(phase, Phase::RetryWaiting);
                assert_eq!(updated.selected_ids, vec!["task:1"]);
                assert_eq!(updated.due_at, at + 2 + [300, 600, 900][number as usize]);
                at = updated.due_at;
            } else {
                assert_eq!(
                    phase,
                    if succeeded {
                        Phase::Succeeded
                    } else {
                        Phase::Failed
                    }
                );
                assert_eq!(updated.attempts.len(), 4);
                assert_eq!(updated.finished_at, Some(at + 2));
            }
        }
    }
}
#[test]
fn exemption_uses_original_completion_time_even_if_success_is_reported_again() {
    let six = timestamp(6);
    let noon = timestamp(12);
    for (finished, qualifies) in [
        (six - 20 * 60, false),
        (six, true),
        (noon - 1, true),
        (noon, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let snapshot = config(root.path());
        let mut store = Store::open(root.path()).unwrap();
        let row = reservation(&mut store, &snapshot, root.path(), finished - 60);
        begin(&mut store, &row, root.path(), "attempt", finished - 45);
        let done = report(BusinessState::Completed, BusinessState::Completed);
        for observed in [finished, (six + 600).max(finished + 60)] {
            assert_eq!(
                daily::finished(&mut store, &row.id, "attempt", &done, None, observed).unwrap(),
                Phase::Succeeded
            );
        }
        let exemption = store.fact("maintenance.exemption", "latest").unwrap();
        assert_eq!(
            exemption.map(|fact| fact.value["finished_at"].clone()),
            qualifies.then(|| json!(finished))
        );
    }
}
#[test]
fn confirmed_disconnect_retries_unfinished_business_without_erasing_success() {
    use planner_execution::{ExecutionOutcome, ExecutionStatus};
    use planner_runtime::core::TransportOutcome;
    let root = tempfile::tempdir().unwrap();
    let snapshot = expert_config(root.path(), "['rewards','infrast']");
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    control(
        &mut store,
        &snapshot,
        root.path(),
        "infrast.orundum.request",
        json!({"profile":"fixture","idempotency_key":"intent"}),
        now,
    );
    let intent_id = daily::intent(&store, "fixture").unwrap().unwrap().intent_id;
    let row = reservation(&mut store, &snapshot, root.path(), now);
    let id = "disconnected";
    begin(&mut store, &row, root.path(), id, now + 10);
    daily::dispatched(&mut store, &row.id, id, now + 11, Some(&snapshot)).unwrap();
    assert!(daily::start_intent(&mut store, "fixture", id, &intent_id, "task:1").unwrap());
    let mut result = report(BusinessState::Completed, BusinessState::Unknown);
    result.outcome = Some(ExecutionOutcome {
        attempt_id: id.into(),
        status: ExecutionStatus::Disconnected,
        businesses: vec![],
        ledger: vec![],
        callback_logs: vec![],
        interrupted_businesses: vec!["task:1".into()],
        reason: Some("fixture disconnected".into()),
    });
    let transport = RunReport {
        attempt_id: id.into(),
        outcome: TransportOutcome::CoreError,
        task_ids: vec![1, 2],
        callbacks: root.path().join("callbacks.jsonl"),
        callback_count: 4,
        enhanced_screenshot: true,
    };
    assert_eq!(
        daily::finished(&mut store, &row.id, id, &result, Some(&transport), now + 12).unwrap(),
        Phase::RetryWaiting
    );
    let retry = daily::get(&store, &row.id).unwrap().unwrap();
    assert_eq!(retry.selected_ids, ["task:1"]);
    assert_eq!(retry.business[0].status, BusinessState::Completed);
    assert_eq!(retry.business[1].status, BusinessState::Unknown);
    assert_eq!(retry.due_at, now + 12 + 300);
    let request = begin(&mut store, &retry, root.path(), "retry", retry.due_at);
    assert_eq!(request.occurrence.selected_ids, ["task:1"]);
    assert_eq!(request.manual_entry.as_deref(), Some(intent_id.as_str()));
    daily::dispatched(
        &mut store,
        &row.id,
        "retry",
        retry.due_at + 1,
        Some(&snapshot),
    )
    .unwrap();
    assert!(daily::start_intent(&mut store, "fixture", "retry", &intent_id, "task:1").unwrap());
}
#[test]
fn inline_uses_profile_policy_and_public_business_names() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let documents = planner_core::config::workspace::Documents {
        daemon: support::daemon_config("execution_timeout=900"),
        accounts: [(
            "fixture".into(),
            "name='fixture'\nenabled=true\n[core.Mall]\nshopping=false\n".into(),
        )]
        .into(),
    };
    let snapshot =
        Snapshot::parse(&documents.encode().unwrap(), &root.join("config.toml")).unwrap();
    let mut store = Store::open(root).unwrap();
    let now = timestamp(4);
    let request = |inline| json!({"profile":"fixture","idempotency_key":"once","expires_at":now+3600,"inline":inline});
    for invalid in [
        json!({"id":"user","tasks":[{"type":"Award"}]}),
        json!({"id":"user","tasks":["rewards"],"times":["05:00"]}),
        json!({"id":"user","tasks":["rewards"],"weekdays":[1]}),
        json!({"id":"user","tasks":["rewards"],"enabled":true}),
        json!({"id":"user","name":"旧显示名","tasks":["credit"]}),
        json!({"tasks":["credit"]}),
    ] {
        assert!(
            daily::control(
                &mut store,
                &snapshot,
                &root.join("config.toml"),
                root,
                "daily.run",
                request(invalid),
                now,
                false,
                true
            )
            .is_err()
        );
    }
    control(
        &mut store,
        &snapshot,
        root,
        "daily.run",
        request(json!({"id":"临时信用","tasks":["credit"],"credit":{"support_battle":false}})),
        now,
    );
    let schedule = &daily::rows(&store).unwrap()[0].definition.schedule;
    assert_eq!(schedule.execution_timeout, 900);
    assert_eq!(schedule.tasks[0].task_type, "Mall");
    assert_eq!(schedule.core.for_task("Mall").unwrap()["shopping"], false);
    assert_eq!(schedule.tasks[0].params["credit_fight"], false);
}

#[test]
fn queue_member_can_register_an_orundum_intent_when_its_timetable_is_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let mut documents = current_documents(
        "tasks=['infrast']\n[schemes.infrast.plans]\nnormal='n.json'\nthree_gold='g.json'\norundum='o.json'\nsell_only='s.json'",
    );
    let mut planning = documents.planning().unwrap();
    planning
        .queues
        .push(planner_core::config::workspace::planning::QueueTemplate {
            id: "rotation".into(),
            accounts: vec!["fixture".into()],
            rounds: 2,
        });
    planning.schedules[0].queue = Some("rotation".into());
    let mut store = Store::open(dir.path()).unwrap();
    for enabled in [false, true] {
        planning.schedules[0].enabled = enabled;
        documents.set_planning(&planning).unwrap();
        let snapshot = parse(dir.path(), &documents);
        let result = daily::control(
            &mut store,
            &snapshot,
            &dir.path().join("config.toml"),
            dir.path(),
            "infrast.orundum.request",
            json!({"profile":"fixture","idempotency_key":"intent"}),
            timestamp(4),
            false,
            true,
        );
        assert_eq!(result.is_ok(), enabled);
    }
}

#[test]
fn missing_or_malformed_base_plan_reaches_planner_without_losing_other_tasks() {
    use planner_planning::daily::{DailyInputs, PreparedState, build_daily_plan};
    let dir = tempfile::tempdir().unwrap();
    let documents = current_documents(
        "tasks=['rewards','infrast']\n[schemes.infrast]\nfile='base.json'\n[schemes.infrast.processing]\nstrategy={'年'=['固源岩组']}",
    );
    let schedule = parse(dir.path(), &documents).config.schedules.remove(0);
    let profiles = dir.path().join("profiles");
    fs::create_dir(&profiles).unwrap();
    let path = profiles.join("base.json");
    for (index, contents) in [None, Some("{invalid"), Some("{}")].into_iter().enumerate() {
        if let Some(contents) = contents {
            fs::write(&path, contents).unwrap();
        }
        let mut definition = daily::Definition {
            profile: None,
            inline_id: None,
            schedule: schedule.clone(),
            files: vec![],
            frozen: false,
        };
        daily::freeze(&mut definition, &dir.path().join(index.to_string())).unwrap();
        let sources =
            planner_daemon::production::frozen_sources(&definition, &Cancellation::new()).unwrap();
        let plan =
            build_daily_plan(&schedule, timestamp(4), &sources, DailyInputs::default()).unwrap();
        assert!(plan.tasks.iter().any(|t| t.task_type == "Award"));
        assert!(!plan.tasks.iter().any(|t| t.task_type == "Infrast"));
        assert!(matches!(
            plan.businesses
                .iter()
                .find(|b| b.id == "task:1")
                .unwrap()
                .state,
            PreparedState::Skipped { .. }
        ));
        assert!(
            plan.diagnostics
                .iter()
                .any(|d| d.kind == "infrast_plan" && d.owners == ["task:1"])
        );
    }
}

#[test]
fn frozen_inputs_are_bounded_verified_and_partial_outputs_are_removed() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut definition = daily::Definition {
        profile: None,
        inline_id: None,
        schedule: snapshot.config.schedules[0].clone(),
        files: vec![],
        frozen: false,
    };
    let source = root.path().join("input.json");
    fs::write(&source, "{}").unwrap();
    definition.schedule.tasks[0].file = Some(source.clone());
    let directory = root.path().join("owned");
    daily::freeze(&mut definition, &directory).unwrap();
    fs::write(&source, "changed original").unwrap();
    daily::freeze(&mut definition, &directory).unwrap();
    fs::write(&definition.files[0].path, vec![0; 16 * 1024 * 1024 + 1]).unwrap();
    assert!(daily::freeze(&mut definition, &directory).is_err());
    definition.frozen = false;
    definition.files.clear();
    let large = root.path().join("z-large.json");
    fs::write(&large, vec![0; 16 * 1024 * 1024 + 1]).unwrap();
    definition.schedule.tasks[1].file = Some(large);
    let partial = root.path().join("partial");
    assert!(daily::freeze(&mut definition, &partial).is_err());
    assert!(fs::read_dir(partial).unwrap().next().is_none());
    assert!(!definition.frozen);
}

#[test]
fn orundum_intent_consumption_requires_actual_evidence_and_stale_observation_cannot_switch_back() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = expert_config(root.path(), "['infrast','fight']");
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    control(
        &mut store,
        &snapshot,
        root.path(),
        "infrast.orundum.request",
        json!({"profile":"fixture","idempotency_key":"intent"}),
        now,
    );
    let intent = daily::intent(&store, "fixture").unwrap().unwrap();
    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "attempt", now + 10);
    assert!(
        !daily::start_intent(
            &mut store,
            "fixture",
            "attempt",
            &intent.intent_id,
            "task:0"
        )
        .is_ok_and(|v| v)
    );
    daily::dispatched(&mut store, &row.id, "attempt", now + 11, Some(&snapshot)).unwrap();
    assert!(
        !daily::start_intent(
            &mut store,
            "fixture",
            "attempt",
            &intent.intent_id,
            "task:1"
        )
        .unwrap()
    );
    assert!(
        daily::start_intent(
            &mut store,
            "fixture",
            "attempt",
            &intent.intent_id,
            "task:0"
        )
        .unwrap()
    );
    let mut applied = daily::AppliedProduction {
        intent_id: intent.intent_id.clone(),
        business_id: "task:0".into(),
        attempt_id: "attempt".into(),
        applied_at: now + 12,
        mode: "orundum".into(),
        evidence: vec!["same".into(); 6],
    };
    assert!(daily::production_applied(&mut store, "fixture", "attempt", &applied).is_err());
    assert_eq!(
        daily::intent(&store, "fixture").unwrap().unwrap().status,
        "applying"
    );
    applied.evidence = (0..6).map(|i| format!("callback:{i}")).collect();
    daily::production_applied(&mut store, "fixture", "attempt", &applied).unwrap();
    daily::production_applied(&mut store, "fixture", "attempt", &applied).unwrap();
    assert!(daily::intent(&store, "fixture").unwrap().is_none());
    assert!(daily::validate_observation(&store, "fixture", now, "normal", None).is_err());
    assert!(daily::validate_observation(&store, "fixture", now, "orundum", None).is_ok());
    assert!(daily::validate_observation(&store, "fixture", now + 13, "normal", None).is_ok());
    let mut evidence = report(BusinessState::Completed, BusinessState::Completed);
    evidence.orundum = Some(applied);
    assert_eq!(
        daily::finished(&mut store, &row.id, "attempt", &evidence, None, now + 14).unwrap(),
        Phase::Succeeded
    );
    assert_eq!(
        daily::finished(&mut store, &row.id, "attempt", &evidence, None, now + 15).unwrap(),
        Phase::Succeeded
    );
    assert_eq!(
        store
            .list(None, 10)
            .unwrap()
            .iter()
            .filter(|op| op.status.terminal())
            .count(),
        3
    );
}

use planner_daemon::{
    Endpoint, Options, Result,
    actor::{self, Handle},
    protocol::Request,
    runtime::{Execution, ManagedWorker, Prepared, Runtime},
};
use planner_runtime::{
    core::{RunReport, StartupNotice},
    worker::{Event, TaskKind},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
};
struct Backend {
    no_worker: AtomicBool,
    clock: AtomicI64,
    gate: AtomicBool,
    complete: Arc<AtomicBool>,
    requests: Mutex<Vec<daily::DailyRequest>>,
    starts: AtomicUsize,
    signals: Arc<Mutex<Vec<Event>>>,
}
impl Runtime for Backend {
    fn now(&self) -> i64 {
        self.clock.load(Ordering::SeqCst)
    }
    fn daily_available(&self) -> bool {
        true
    }
    fn prepare_daily_logged(
        &self,
        request: &daily::DailyRequest,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
        sink: &planner_daemon::logging::Sink<'_>,
    ) -> std::result::Result<Prepared, daily::DailyFailure> {
        sink(planner_daemon::logging::record(
            "daemon",
            "info",
            "resources",
            "隔离测试：资源准备进度。",
        ));
        self.prepare_daily(request, config, root, cancel)
    }
    fn prepare_daily(
        &self,
        request: &daily::DailyRequest,
        config: &Snapshot,
        _: &Path,
        cancel: &Cancellation,
    ) -> std::result::Result<Prepared, daily::DailyFailure> {
        self.requests.lock().unwrap().push(request.clone());
        while self.gate.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if cancel.is_cancelled() {
            return Err(daily::DailyFailure {
                kind: daily::FailureKind::Cancelled,
            });
        }
        if request.occurrence.profile == "offline-fixture" {
            return Err(daily::DailyFailure {
                kind: daily::FailureKind::NotRunning,
            });
        }
        if self.no_worker.load(Ordering::SeqCst) {
            let mut binding = manifest_binding(vec![configured(
                0,
                planner_planning::daily::PreparedState::Failed {
                    reason: "fixture preparation failure".into(),
                },
            )]);
            binding
                .diagnostics
                .push(planner_planning::daily::PreparationDiagnostic {
                    kind: "catalog".into(),
                    reason: "fixture unavailable".into(),
                    owners: vec!["task:0".into()],
                });
            return Ok(Prepared {
                binding,
                pins: vec![],
                asset_pins: vec![],
                initial_report: Some(BusinessReport {
                    tasks: vec![Business {
                        id: "task:0".into(),
                        status: BusinessState::Failed,
                        evidence: vec![],
                        retryable: false,
                        reason: Some("fixture preparation failure".into()),
                    }],
                    cancelled: false,
                    recovery_required: false,
                    orundum: None,
                    outcome: None,
                }),
            });
        }
        Ok(Prepared {
            asset_pins: Vec::new(),
            initial_report: None,
            binding: Binding {
                activity_lifetimes: vec![],
                asset_dependencies: Vec::new(),
                executor_request: None,
                business_manifest: Vec::new(),
                activity_scope: Vec::new(),
                diagnostics: Vec::new(),
                profile: request.occurrence.profile.clone(),
                emulator_name: config
                    .config
                    .profiles
                    .iter()
                    .find(|profile| profile.name == request.occurrence.profile)
                    .unwrap()
                    .emulator_name()
                    .into(),
                dependencies: vec![],
                spec: None,
            },
            pins: vec![],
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
        Err("static fixture disabled".into())
    }
    fn start(&self, _: &Prepared, _: &Path) -> Result<Box<dyn ManagedWorker>> {
        let attempt = self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(DailyWorker {
            ready: false,
            admitted: None,
            cancelled: false,
            complete: self.complete.clone(),
            attempt,
            signals: self.signals.clone(),
        }))
    }
    fn emulators(&self, _: &Snapshot) -> Result<Value> {
        Ok(json!([]))
    }
}
struct DailyWorker {
    ready: bool,
    admitted: Option<bool>,
    cancelled: bool,
    complete: Arc<AtomicBool>,
    attempt: usize,
    signals: Arc<Mutex<Vec<Event>>>,
}
impl ManagedWorker for DailyWorker {
    fn poll(&mut self) -> Result<Vec<Event>> {
        if !self.ready {
            self.ready = true;
            Ok(vec![Event::Ready])
        } else if self.admitted == Some(true) {
            Ok(std::mem::take(&mut *self.signals.lock().unwrap()))
        } else {
            Ok(vec![])
        }
    }
    fn admit(&mut self, allowed: bool) -> Result<()> {
        self.admitted = Some(allowed);
        Ok(())
    }
    fn cancel(&mut self) -> Result<()> {
        self.cancelled = true;
        Ok(())
    }
    fn try_exit(&mut self) -> Result<Option<bool>> {
        Ok((self.admitted.is_some() && self.complete.load(Ordering::SeqCst)).then_some(true))
    }
    fn report(&self) -> Option<RunReport> {
        None
    }
    fn business_report(&self) -> Option<BusinessReport> {
        Some(if self.attempt == 0 {
            report(BusinessState::Completed, BusinessState::Failed)
        } else {
            BusinessReport {
                tasks: vec![Business {
                    id: "task:1".into(),
                    status: BusinessState::Completed,
                    evidence: vec!["fresh:callback".into()],
                    retryable: false,
                    reason: Some("fixture business evidence".into()),
                }],
                cancelled: self.cancelled,
                recovery_required: false,
                orundum: None,
                outcome: None,
            }
        })
    }
    fn failure(&self) -> bool {
        false
    }
    fn terminate(&mut self) -> Result<()> {
        self.complete.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn request_termination(&mut self) -> Result<()> {
        // Exit observation is driven separately so the test can inspect pending ownership.
        Ok(())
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
    let start = std::time::Instant::now();
    loop {
        let value = rpc(handle, method, params.clone());
        if condition(&value) {
            return value;
        }
        assert!(start.elapsed().as_secs() < 10, "condition timeout {value}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
#[test]
fn web_status_and_logs_show_the_started_inline_scheme() {
    let root = tempfile::tempdir().unwrap();
    publish_config(root.path());
    let now = timestamp(3);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(false),
        clock: AtomicI64::new(now),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(false)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend.clone());
    let accepted = rpc(
        &actor.handle,
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"progress","inline":{"id":"临时刷图","tasks":["fight"]},"expires_at":now+3000}),
    );
    let operation = json!({"operation_id":accepted["operation_id"]});
    wait(&actor.handle, "operation.get", operation.clone(), |v| {
        v["status"] == "running"
    });
    let before = rpc(&actor.handle, "daemon.status", json!({}));
    backend.signals.lock().unwrap().push(Event::Running);
    let status = wait(&actor.handle, "daemon.status", json!({}), |v| {
        !v["active_runs"][0].is_null()
    });
    let run = &status["active_runs"][0];
    assert_eq!(run["profile"], "fixture");
    assert_eq!(run["scheme"], "临时刷图");
    assert_eq!(run["emulator"], "fixture");
    assert_eq!(run["startedAt"], now);
    assert_eq!(before["active_runs"], json!([]));
    for task in [
        TaskKind::Fight,
        TaskKind::ActivityReward,
        TaskKind::ActivityShop,
    ] {
        backend
            .signals
            .lock()
            .unwrap()
            .push(Event::TaskChanged { task: Some(task) });
    }
    wait(&actor.handle, "daemon.status", json!({}), |v| {
        v["active_runs"][0]["currentTask"] == "活动商店兑换"
    });
    let logs = rpc(
        &actor.handle,
        "logs.list",
        json!({"order":"newest","limit":20}),
    );
    assert!(logs["entries"].as_array().unwrap().iter().any(|entry| {
        entry["channel"] == "profile:fixture"
            && entry["stage"] == "run"
            && entry["message"].as_str().unwrap().contains("临时刷图")
    }));
    assert_eq!(
        logs["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["stage"] == "task")
            .map(|entry| entry["message"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "正在执行活动商店兑换。",
            "正在执行活动领奖。",
            "正在执行作战。"
        ]
    );
    backend
        .signals
        .lock()
        .unwrap()
        .push(Event::TaskChanged { task: None });
    wait(&actor.handle, "daemon.status", json!({}), |v| {
        v["active_runs"][0].is_object() && v["active_runs"][0]["currentTask"].is_null()
    });
    backend.complete.store(true, Ordering::SeqCst);
    wait(&actor.handle, "daemon.status", json!({}), |v| {
        v["active_runs"] == json!([])
    });
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}

#[test]
fn terminal_result_waits_for_worker_exit_then_retries_after_stall_cleanup() {
    let root = tempfile::tempdir().unwrap();
    publish_config(root.path());
    let now = timestamp(3);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(false),
        clock: AtomicI64::new(now),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(false)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend.clone());
    let accepted = rpc(
        &actor.handle,
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"exit-stall","schedule_id":"daily","expires_at":now+3000}),
    );
    let operation = json!({"operation_id":accepted["operation_id"]});
    let running = wait(&actor.handle, "operation.get", operation.clone(), |v| {
        v["status"] == "running"
    });
    backend.signals.lock().unwrap().push(Event::Result {
        report: RunReport {
            attempt_id: running["result"]["attempt_id"].as_str().unwrap().into(),
            outcome: planner_runtime::core::TransportOutcome::CoreError,
            task_ids: vec![],
            callbacks: Default::default(),
            callback_count: 0,
            enhanced_screenshot: true,
        },
    });
    let view = wait(&actor.handle, "operation.get", operation.clone(), |v| {
        v["finalization"]["reported_outcome"] == "core_error"
    });
    assert_eq!(view["status"], "running");
    assert_eq!(view["finalization"]["termination_requested"], false);
    let alerts = json!({"profile":"fixture","active_only":true});
    let has_stall = |v: &Value| {
        v.as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "executor_exit_stalled")
    };
    wait(&actor.handle, "alert.list", alerts.clone(), has_stall);
    assert_eq!(
        rpc(&actor.handle, "operation.get", operation.clone())["finalization"]["termination_requested"],
        true
    );
    let logs = rpc(
        &actor.handle,
        "logs.list",
        json!({"channel":"profile:fixture"}),
    );
    assert_eq!(
        logs["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["stage"] == "finalization" && entry["level"] == "error")
            .count(),
        2
    );
    backend.complete.store(true, Ordering::SeqCst);
    let terminal = wait(&actor.handle, "operation.get", operation, |v| {
        v["result"]["status"] == "retry_waiting"
    });
    assert_eq!(terminal["result"]["retry_number"], 1);
    let logs = rpc(
        &actor.handle,
        "logs.list",
        json!({"channel":"profile:fixture"}),
    );
    assert_eq!(
        logs["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| {
                entry["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("已安排第 1 次重试"))
            })
            .count(),
        1
    );
    assert!(terminal["finalization"].is_null());
    wait(&actor.handle, "alert.list", alerts, |v| !has_stall(v));
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}
#[test]
fn startup_stall_is_visible_while_running_and_clears_on_progress() {
    let root = tempfile::tempdir().unwrap();
    publish_config(root.path());
    let now = timestamp(3);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(false),
        clock: AtomicI64::new(now),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(false)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend.clone());
    let accepted = rpc(
        &actor.handle,
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"startup","schedule_id":"daily","expires_at":now+3000}),
    );
    let operation = json!({"operation_id":accepted["operation_id"]});
    wait(&actor.handle, "operation.get", operation.clone(), |v| {
        v["status"] == "running"
    });
    let alerts = json!({"profile":"fixture","active_only":true});
    backend.signals.lock().unwrap().push(Event::Startup {
        notice: StartupNotice::Stalled,
    });
    wait(&actor.handle, "alert.list", alerts.clone(), |v| {
        v.as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "startup_stalled")
    });
    assert_eq!(
        rpc(&actor.handle, "operation.get", operation)["status"],
        "running"
    );
    let logs = rpc(
        &actor.handle,
        "logs.list",
        json!({"channel":"profile:fixture"}),
    );
    assert!(logs["entries"].as_array().unwrap().iter().any(|e| {
        e["level"] == "warning" && e["message"].as_str().unwrap().contains("StartUp")
    }));
    backend.signals.lock().unwrap().push(Event::Startup {
        notice: StartupNotice::Cleared,
    });
    wait(&actor.handle, "alert.list", alerts, |v| {
        v.as_array().unwrap().is_empty()
    });
    backend.complete.store(true, Ordering::SeqCst);
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}
#[test]
fn mumu_identity_loss_alerts_before_executor_exit() {
    let root = tempfile::tempdir().unwrap();
    publish_config(root.path());
    let now = timestamp(3);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(false),
        clock: AtomicI64::new(now),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(false)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend.clone());
    let accepted = rpc(
        &actor.handle,
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"mumu-identity","schedule_id":"daily","expires_at":now+3000}),
    );
    let operation = json!({"operation_id":accepted["operation_id"]});
    let running = wait(&actor.handle, "operation.get", operation.clone(), |v| {
        v["status"] == "running"
    });
    let attempt = running["result"]["attempt_id"].as_str().unwrap();
    backend.signals.lock().unwrap().extend([
        Event::MuMuIdentityUnavailable,
        Event::MuMuIdentityUnavailable,
    ]);
    let alerts = json!({"profile":"fixture","active_only":true});
    wait(&actor.handle, "alert.list", alerts.clone(), |v| {
        v.as_array().unwrap().iter().any(|item| {
            item["kind"] == "mumu_identity_unavailable" && item["operation_id"] == attempt
        })
    });
    let logs = rpc(
        &actor.handle,
        "logs.list",
        json!({"channel":"profile:fixture"}),
    );
    assert_eq!(
        logs["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| {
                entry["stage"] == "execution"
                    && entry["level"] == "error"
                    && entry["message"].as_str().unwrap().contains("MuMu")
            })
            .count(),
        1
    );
    assert_eq!(
        rpc(&actor.handle, "operation.get", operation)["status"],
        "running"
    );
    backend.complete.store(true, Ordering::SeqCst);
    wait(&actor.handle, "alert.list", alerts, |v| {
        !v.as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "mumu_identity_unavailable")
    });
    assert!(
        rpc(&actor.handle, "alert.list", json!({"profile":"fixture"}))
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["kind"] != "mumu_identity_unavailable")
    );
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}
fn start_actor(root: &Path, backend: Arc<Backend>) -> actor::Running {
    actor::start(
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
        backend,
    )
    .unwrap()
}
#[test]
fn upgrade_recovers_exemption_from_archived_task_without_login_receipt() {
    let root = tempfile::tempdir().unwrap();
    publish_config(root.path());
    let snapshot = Snapshot::load(&root.path().join("config.toml")).unwrap();
    let mut store = Store::open(&root.path().join("daemon/state")).unwrap();
    let finished = timestamp(6);
    let row = reservation(&mut store, &snapshot, root.path(), finished - 60);
    begin(
        &mut store,
        &row,
        root.path(),
        "winning-attempt",
        finished - 40,
    );
    let done = report(BusinessState::Completed, BusinessState::Completed);
    assert_eq!(
        daily::finished(
            &mut store,
            &row.id,
            "winning-attempt",
            &done,
            None,
            finished
        )
        .unwrap(),
        Phase::Succeeded
    );
    // Simulate the previous layout: the terminal archive exists without a completion index.
    let indexed = store
        .fact("maintenance.exemption", "latest")
        .unwrap()
        .unwrap();
    store
        .commit_control(
            &[planner_core::state::FactChange {
                namespace: "maintenance.exemption".into(),
                key: "latest".into(),
                expected: Some(indexed.version),
                value: None,
            }],
            &[],
            &[],
        )
        .unwrap();
    drop(store);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(true),
        clock: AtomicI64::new(timestamp(7)),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(true)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend);
    let status = rpc(&actor.handle, "daemon.status", json!({}));
    assert_eq!(status["maintenance_exemption"]["occurrence_id"], row.id);
    assert_eq!(status["maintenance_exemption"]["finished_at"], finished);
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}
#[test]
fn shared_runtime_prepare_holds_due_accounts_until_parallel_dispatch() {
    use planner_daemon::maintenance as m;
    struct RuntimeMaintenance(AtomicBool);
    impl m::Backend for RuntimeMaintenance {
        fn execute(
            &self,
            request: &m::Request,
            _: &Snapshot,
            _: &m::Context,
            cancel: &Cancellation,
            _: &dyn m::Barriers,
        ) -> Result<m::Outcome> {
            assert!(matches!(request, m::Request::RuntimePrepare));
            while self.0.load(Ordering::SeqCst) && !cancel.is_cancelled() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err("fixture resource preparation failed".into())
        }
    }

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let mut documents = Documents {
        daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
        accounts: Default::default(),
    };
    for name in ["first", "second"] {
        documents.daemon.push_str(&timer(name, "daily", &["04:00"]));
        documents.accounts.insert(
            name.into(),
            format!("name='{name}'\nenabled=true\n[[schemes]]\nid='daily'\ntasks=['rewards']\n"),
        );
    }
    planner_core::config::publish_source(&path, &documents.encode().unwrap(), None).unwrap();
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(false),
        clock: AtomicI64::new(timestamp(3)),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(false)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let maintenance = Arc::new(RuntimeMaintenance(AtomicBool::new(true)));
    let actor = actor::start_with_maintenance(
        Options {
            config: path,
            state_dir: root.path().join("daemon"),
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
        backend.clone(),
        Some(maintenance.clone()),
    )
    .unwrap();
    let ack = rpc(
        &actor.handle,
        "runtime.prepare",
        json!({"idempotency_key":"prepare-runtime"}),
    );
    backend.clock.store(timestamp(4), Ordering::SeqCst);
    for profile in ["first", "second"] {
        let state = wait(
            &actor.handle,
            "daily.status",
            json!({"profile":profile}),
            |value| !value["occurrences"].as_array().unwrap().is_empty(),
        );
        assert_eq!(state["occurrences"][0]["status"], "pending");
        assert!(state["occurrences"][0]["attempt_id"].is_null());
    }
    assert!(backend.requests.lock().unwrap().is_empty());
    maintenance.0.store(false, Ordering::SeqCst);
    wait(
        &actor.handle,
        "operation.get",
        json!({"operation_id":ack["operation_id"]}),
        |value| value["status"] == "failed",
    );
    for profile in ["first", "second"] {
        wait(
            &actor.handle,
            "daily.status",
            json!({"profile":profile}),
            |value| value["occurrences"][0]["status"] == "running",
        );
    }
    assert_eq!(backend.starts.load(Ordering::SeqCst), 2);
    backend.complete.store(true, Ordering::SeqCst);
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}
#[test]
fn actor_reprepares_failed_business_and_cancel_during_preparation_does_not_release_occupancy() {
    let root = tempfile::tempdir().unwrap();
    publish_config(root.path());
    let now = timestamp(3);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(false),
        clock: AtomicI64::new(now),
        gate: AtomicBool::new(true),
        complete: Arc::new(AtomicBool::new(true)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend.clone());
    let accepted = rpc(
        &actor.handle,
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"cancel","schedule_id":"daily","expires_at":now+3000}),
    );
    let id = accepted["operation_id"].as_str().unwrap();
    wait(
        &actor.handle,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["status"] == "preparing",
    );
    let runs = rpc(
        &actor.handle,
        "account.overview",
        json!({"profile":"fixture"}),
    );
    let occurrence = &runs["runs"][0]["occurrenceId"];
    assert!(
        actor
            .handle
            .call(Request {
                request_id: "wrong-stop".into(),
                method: "daily.stop".into(),
                params: json!({"profile":"other","occurrence_id":occurrence}),
            })
            .is_err()
    );
    rpc(
        &actor.handle,
        "daily.stop",
        json!({"profile":"fixture","occurrence_id":occurrence}),
    );
    let stopping = rpc(
        &actor.handle,
        "account.overview",
        json!({"profile":"fixture"}),
    );
    assert_eq!(stopping["runs"][0]["stopping"], true);
    assert_eq!(
        rpc(&actor.handle, "operation.get", json!({"operation_id":id}))["status"],
        "preparing"
    );
    let blocked=actor.handle.call(Request{request_id:"busy".into(),method:"execution.run".into(),params:json!({"profile":"fixture","idempotency_key":"blocked","tasks":[{"name":"Award","params":{}}]})});
    assert!(blocked.is_err());
    backend.gate.store(false, Ordering::SeqCst);
    wait(
        &actor.handle,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["status"] == "cancelled",
    );
    assert_eq!(backend.starts.load(Ordering::SeqCst), 0);
    let accepted = rpc(
        &actor.handle,
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"retry","schedule_id":"daily","expires_at":now+3000}),
    );
    let id = accepted["operation_id"].as_str().unwrap();
    let waiting = wait(
        &actor.handle,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["status"] == "queued" && v["result"]["status"] == "retry_waiting",
    );
    let due = waiting["result"]["due_at"].as_i64().unwrap();
    assert_eq!(due, now + 300);
    let runs = rpc(
        &actor.handle,
        "account.overview",
        json!({"profile":"fixture"}),
    );
    let current = &runs["runs"][0];
    assert_eq!(current["phase"], "retry_waiting");
    assert_eq!(current["dueAt"], due);
    assert_eq!(current["attemptId"], waiting["result"]["attempt_id"]);
    let params = json!({
        "profile":"fixture","occurrence_id":waiting["result"]["occurrence_id"],
        "attempt_id":waiting["result"]["attempt_id"],"idempotency_key":"resume-wait"
    });
    let ack = rpc(&actor.handle, "daily.retry_now", params.clone());
    assert_eq!(rpc(&actor.handle, "daily.retry_now", params), ack);
    wait(
        &actor.handle,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["status"] == "succeeded",
    );
    let requests = backend.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].occurrence.selected_ids, vec!["task:1"]);
    assert_ne!(requests[1].attempt_id, requests[2].attempt_id);
    drop(requests);
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}

#[test]
fn manual_retry_requires_final_failed_evidence_and_preserves_original_task_order() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "failed-attempt", now + 10);
    daily::dispatched(
        &mut store,
        &row.id,
        "failed-attempt",
        now + 10,
        Some(&snapshot),
    )
    .unwrap();
    let mut failed = report(BusinessState::Failed, BusinessState::Failed);
    for business in &mut failed.tasks {
        business.retryable = false;
    }
    daily::finished(
        &mut store,
        &row.id,
        "failed-attempt",
        &failed,
        None,
        now + 11,
    )
    .unwrap();
    let params = json!({"profile":"fixture","idempotency_key":"retry","occurrence_id":row.id,"expected_revision":snapshot.revision,"task_ids":["task:1","task:0"],"expires_at":now+4000});
    let ack = control(
        &mut store,
        &snapshot,
        root.path(),
        "daily.retry",
        params.clone(),
        now + 12,
    );
    let retry = daily::rows(&store)
        .unwrap()
        .into_iter()
        .find(|row| row.operation_id.as_deref() == ack["operation_id"].as_str())
        .unwrap();
    assert_eq!(retry.selected_ids, vec!["task:0", "task:1"]);
    assert_eq!(retry.retry_of, Some(row.id.clone()));
    let request = begin(&mut store, &retry, root.path(), "retry-attempt", now + 12);
    assert_eq!(request.occurrence.selected_ids, vec!["task:0", "task:1"]);
    let mut changed = params;
    changed["idempotency_key"] = json!("stale");
    changed["expected_revision"] = json!("other-revision");
    assert!(
        daily::control(
            &mut store,
            &snapshot,
            &root.path().join("config.toml"),
            root.path(),
            "daily.retry",
            changed,
            now + 12,
            false,
            true
        )
        .is_err()
    );
}

#[test]
fn disconnected_production_backend_is_explicitly_unavailable_without_an_accepted_operation() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut store = Store::open(root.path()).unwrap();

    let error=daily::control(&mut store,&snapshot,&root.path().join("config.toml"),root.path(),"daily.run",json!({"profile":"fixture","idempotency_key":"unavailable","schedule_id":"daily","expires_at":timestamp(4)+100}),timestamp(4),false,false).unwrap_err();
    assert!(matches!(
        error.code,
        planner_daemon::protocol::Code::Unavailable
    ));
    assert!(store.find("unavailable").unwrap().is_none());
    assert!(daily::rows(&store).unwrap().is_empty());
}

#[test]
fn closed_instance_and_expired_second_admission_finish_without_automatic_replay() {
    for (kind, expected) in [
        (daily::FailureKind::NotRunning, Phase::NotRunning),
        (daily::FailureKind::Expired, Phase::Expired),
    ] {
        let root = tempfile::tempdir().unwrap();
        let snapshot = config(root.path());
        let mut store = Store::open(root.path()).unwrap();

        let now = timestamp(4);
        let row = reservation(&mut store, &snapshot, root.path(), now);
        begin(&mut store, &row, root.path(), "attempt", now + 10);
        assert!(
            !daily::dispatched(
                &mut store,
                &row.id,
                "attempt",
                row.expires_at,
                Some(&snapshot)
            )
            .unwrap()
        );
        assert_eq!(
            store.get("attempt").unwrap().unwrap().status,
            Status::Preparing
        );
        assert_eq!(
            daily::preparation_failed(
                &mut store,
                &row.id,
                "attempt",
                &daily::DailyFailure { kind },
                row.expires_at
            )
            .unwrap(),
            expected
        );
        assert!(store.fact("execution", "attempt").unwrap().is_none());
        assert!(
            daily::due(
                &mut store,
                Some(&snapshot),
                row.expires_at + 1000,
                false,
                false
            )
            .unwrap()
            .is_empty()
        );
    }
}

#[test]
fn positive_typed_ledgers_commit_with_unknown_attempt_and_queries_do_not_consume_them() {
    use planner_execution::{EvidenceRef, ExecutionOutcome, ExecutionStatus, LedgerEvent};
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "evidence-attempt", now + 10);
    daily::dispatched(
        &mut store,
        &row.id,
        "evidence-attempt",
        now + 11,
        Some(&snapshot),
    )
    .unwrap();
    let proof = vec![EvidenceRef {
        log: "private/callbacks.jsonl".into(),
        line: 1,
        observed_at_ms: (now as u64 + 12) * 1000,
    }];
    let outcome = ExecutionOutcome {
        attempt_id: "evidence-attempt".into(),
        status: ExecutionStatus::RecoveryRequired,
        businesses: vec![],
        ledger: vec![
            LedgerEvent::StageCleared {
                activity_id: "act".into(),
                stage_id: "stage".into(),
                is_raid: true,
                script_id: 1,
                evidence: proof.clone(),
            },
            LedgerEvent::StageCleared {
                activity_id: "act".into(),
                stage_id: "non-raid".into(),
                is_raid: false,
                script_id: 2,
                evidence: proof.clone(),
            },
            LedgerEvent::ProxyStageCleared {
                activity_id: "act".into(),
                stage_id: "proxy".into(),
                evidence: proof.clone(),
            },
            LedgerEvent::StoryViewed {
                activity_id: "act".into(),
                stage_id: "story".into(),
                evidence: proof.clone(),
            },
            LedgerEvent::ShopNavigation {
                activity_id: "act".into(),
                fingerprint: "shop-fingerprint".into(),
                navigation_revision: "nav-version".into(),
                status: planner_planning::shop::NavigationStatus::Succeeded,
                evidence: proof.clone(),
            },
            LedgerEvent::ShopNavigation {
                activity_id: "act".into(),
                fingerprint: "shop-fingerprint".into(),
                navigation_revision: "nav-version".into(),
                status: planner_planning::shop::NavigationStatus::Disabled,
                evidence: proof.clone(),
            },
            LedgerEvent::CreditFightCompleted {
                observed_at_ms: (now as u64 + 12) * 1000,
                evidence: proof.clone(),
            },
            LedgerEvent::WeeklyQuota {
                stage: "weekly".into(),
                current: 1800,
                total: 1800,
                observed_at_ms: (now as u64 + 12) * 1000,
                evidence: proof,
            },
        ],
        callback_logs: vec!["private/callbacks.jsonl".into()],
        interrupted_businesses: vec!["task:1".into()],
        reason: Some("unknown second business".into()),
    };
    let mut result = report(BusinessState::Completed, BusinessState::Unknown);
    result.recovery_required = true;
    result.outcome = Some(outcome);
    assert_eq!(
        daily::finished(
            &mut store,
            &row.id,
            "evidence-attempt",
            &result,
            None,
            now + 13
        )
        .unwrap(),
        Phase::RecoveryRequired
    );
    let facts = planner_daemon::ledger::preparation_facts(&store, "fixture").unwrap();
    assert!(facts.completed["act"].contains(&("stage".into(), true)));
    let saved = daily::get(&store, &row.id).unwrap().unwrap();
    assert!(saved.cleared_this_run["act"].contains(&("non-raid".into(), false)));
    assert!(saved.cleared_this_run["act"].contains(&("story".into(), false)));
    assert!(facts.completed["act"].contains(&("non-raid".into(), false)));
    assert!(facts.completed["act"].contains(&("story".into(), false)));
    assert_eq!(store.facts("ledger.stage").unwrap().len(), 3);
    assert!(store.facts("ledger.weekly").unwrap().is_empty());
    assert!(facts.credit_fight_days.contains("2026-11-14"));
    assert!(
        planner_daemon::ledger::preparation_facts(&store, "other")
            .unwrap()
            .credit_fight_days
            .is_empty()
    );
    assert_eq!(
        facts.navigation_bindings["act"].navigation_revision,
        "nav-version"
    );
    assert_eq!(
        facts.navigation_status["act"],
        planner_planning::shop::NavigationStatus::Succeeded
    );
    assert!(
        planner_daemon::ledger::preparation_facts(&store, "other")
            .unwrap()
            .completed
            .is_empty()
    );
    assert!(
        store
            .fact("execution", "evidence-attempt")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .fact("ledger.attempt", "evidence-attempt")
            .unwrap()
            .is_some()
    );
    let reference = store
        .fact("ledger.attempt", "evidence-attempt")
        .unwrap()
        .unwrap();
    assert!(reference.value.get("outcome").is_none());
    assert_eq!(reference.value["sha256"].as_str().unwrap().len(), 64);
    assert!(
        store
            .get("evidence-attempt")
            .unwrap()
            .unwrap()
            .result
            .unwrap()["execution_outcome"]
            .is_object()
    );
    let count = store.events(0, 1000).unwrap().len();
    assert_eq!(
        daily::finished(
            &mut store,
            &row.id,
            "evidence-attempt",
            &result,
            None,
            now + 14
        )
        .unwrap(),
        Phase::RecoveryRequired
    );
    assert_eq!(store.events(0, 1000).unwrap().len(), count);
    let view = daily::get(&store, &row.id).unwrap().unwrap().view();
    assert!(!view.to_string().contains("interrupted_businesses"));
}

fn configured(
    index: usize,
    state: planner_planning::daily::PreparedState,
) -> planner_planning::daily::AdmittedBusiness {
    use planner_planning::daily::*;
    AdmittedBusiness {
        id: format!("task:{index}"),
        kind: BusinessKind::Configured {
            task_index: index,
            task_type: if index == 0 { "Award" } else { "Fight" }.into(),
        },
        scope: BusinessScope::Occurrence,
        state,
        dependencies: vec![],
    }
}
fn reward() -> planner_planning::daily::AdmittedBusiness {
    use planner_planning::daily::*;
    AdmittedBusiness {
        id: "reward:activity".into(),
        kind: BusinessKind::Reward {
            fight_task_index: None,
            activity_id: "activity".into(),
        },
        scope: BusinessScope::Occurrence,
        state: PreparedState::Ready,
        dependencies: vec![],
    }
}
fn manifest_binding(manifest: Vec<planner_planning::daily::AdmittedBusiness>) -> Binding {
    Binding {
        activity_lifetimes: vec![],
        profile: "fixture".into(),
        emulator_name: "fixture".into(),
        dependencies: vec![],
        asset_dependencies: vec![],
        executor_request: None,
        business_manifest: manifest,
        activity_scope: vec![],
        diagnostics: vec![],
        spec: None,
    }
}
#[test]
fn cancelled_daily_attempt_stays_cancelled_after_a_worker_exits_without_a_report() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let now = timestamp(5);
    let mut store = Store::open(root.path()).unwrap();
    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "attempt", now + 10);
    store.cancel("attempt").unwrap();
    let missing = BusinessReport {
        tasks: Vec::new(),
        cancelled: false,
        recovery_required: true,
        orundum: None,
        outcome: None,
    };
    assert_eq!(
        daily::finished_after_exit(&mut store, &row.id, "attempt", &missing, None, now + 11)
            .unwrap(),
        Phase::Cancelled
    );
    assert_eq!(
        store.get("attempt").unwrap().unwrap().status,
        Status::Cancelled
    );
}

fn business(id: &str, status: BusinessState, retryable: bool) -> Business {
    Business {
        id: id.into(),
        status,
        evidence: vec!["fixture:typed-proof".into()],
        retryable,
        reason: None,
    }
}
#[test]
fn rejected_native_base_plan_preserves_other_warnings_and_finishes_the_day() {
    use planner_planning::daily::{BusinessKind, PreparationDiagnostic, PreparedState};
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("profiles")).unwrap();
    fs::write(
        root.path().join("profiles/base.json"),
        r#"{"plans":[{"rooms":{"manufacture":3}}]}"#,
    )
    .unwrap();
    let documents =
        current_documents("tasks=['rewards','infrast']\n[schemes.infrast]\nfile='base.json'");
    let snapshot = parse(root.path(), &documents);
    let now = timestamp(5);
    let mut store = Store::open(root.path()).unwrap();
    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "attempt", now + 10);
    let mut base = configured(1, PreparedState::Ready);
    base.kind = BusinessKind::Configured {
        task_index: 1,
        task_type: "Infrast".into(),
    };
    let mut binding = manifest_binding(vec![configured(0, PreparedState::Ready), base]);
    binding.diagnostics.push(PreparationDiagnostic {
        kind: "source:catalog".into(),
        reason: "catalog warning".into(),
        owners: vec![],
    });
    daily::prepared(&mut store, &row.id, "attempt", &binding, true, now + 10).unwrap();
    let mut report = report(BusinessState::Completed, BusinessState::Skipped);
    report.outcome = Some(serde_json::from_value(json!({
        "attempt_id":"attempt","status":"finished","businesses":[{
            "id":"task:1","status":"skipped","reason":"Core 拒绝排班","task_ids":[],"evidence":[],
            "details":{"infrast_plan_rejected":true}
        }],"ledger":[],"callback_logs":[],"interrupted_businesses":[]
    })).unwrap());
    assert_eq!(
        daily::finished_after_exit(&mut store, &row.id, "attempt", &report, None, now + 20)
            .unwrap(),
        Phase::Succeeded
    );
    let warnings = store
        .fact("daily.issues", "fixture")
        .unwrap()
        .unwrap()
        .value;
    assert_eq!(warnings["issues"][0]["kind"], "source:catalog");
    assert_eq!(
        warnings["issues"][1],
        json!({"kind":"infrast_plan","reason":"Core 拒绝排班","owners":["task:1"]})
    );
    assert_eq!(
        daily::get(&store, &row.id)
            .unwrap()
            .unwrap()
            .diagnostics
            .len(),
        2
    );
}
#[test]
fn admitted_reward_retries_alone_without_replaying_successful_configured_businesses() {
    use planner_planning::daily::PreparedState;
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let now = timestamp(5) + 40 * 60;
    let mut store = Store::open(root.path()).unwrap();

    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "first", now + 10);
    let first = manifest_binding(vec![
        configured(0, PreparedState::Ready),
        configured(1, PreparedState::Ready),
        reward(),
    ]);
    daily::prepared(&mut store, &row.id, "first", &first, true, now + 10).unwrap();
    let failed = BusinessReport {
        tasks: vec![
            business("task:0", BusinessState::Completed, false),
            business("task:1", BusinessState::Completed, false),
            business("reward:activity", BusinessState::Failed, true),
        ],
        cancelled: false,
        recovery_required: false,
        orundum: None,
        outcome: None,
    };
    assert_eq!(
        daily::finished(&mut store, &row.id, "first", &failed, None, now + 11).unwrap(),
        Phase::RetryWaiting
    );
    let waiting = daily::get(&store, &row.id).unwrap().unwrap();
    assert_eq!(waiting.selected_ids, ["reward:activity"]);
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    let retried_at = timestamp(6) + 10 * 60 - 1;
    assert!(
        store
            .fact("maintenance.exemption", "latest")
            .unwrap()
            .is_none()
    );
    let request = begin(&mut store, &waiting, root.path(), "retry", retried_at);
    assert_eq!(request.occurrence.selected_ids, ["reward:activity"]);
    let mut invalid = manifest_binding(vec![configured(0, PreparedState::Ready), reward()]);
    assert!(daily::prepared(&mut store, &row.id, "retry", &invalid, true, retried_at).is_err());
    invalid.business_manifest.remove(0);
    daily::prepared(&mut store, &row.id, "retry", &invalid, true, retried_at).unwrap();
    let done = BusinessReport {
        tasks: vec![business("reward:activity", BusinessState::Completed, false)],
        ..failed
    };
    assert_eq!(
        daily::finished(&mut store, &row.id, "retry", &done, None, retried_at + 1).unwrap(),
        Phase::Succeeded
    );
    let exemption = store
        .fact("maintenance.exemption", "latest")
        .unwrap()
        .unwrap()
        .value;
    assert_eq!(exemption["occurrence_id"], row.id);
    assert_eq!(exemption["attempt_id"], "retry");
    assert_eq!(exemption["finished_at"], timestamp(6) + 10 * 60);
    let final_row = daily::get(&store, &row.id).unwrap().unwrap();
    assert_eq!(final_row.business.len(), 3);
    assert!(
        final_row
            .business
            .iter()
            .all(|b| b.status == BusinessState::Completed)
    );
    assert_eq!(final_row.attempts[1].task_ids, ["reward:activity"]);
}
#[test]
fn actor_finishes_known_preparation_failure_without_creating_or_running_worker() {
    let root = tempfile::tempdir().unwrap();
    publish_config(root.path());
    let now = timestamp(3);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(true),
        clock: AtomicI64::new(now),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(true)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend.clone());
    let accepted = rpc(
        &actor.handle,
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"known-prep","schedule_id":"daily","expires_at":now+3000}),
    );
    let value = wait(
        &actor.handle,
        "operation.get",
        json!({"operation_id":accepted["operation_id"]}),
        |value| value["status"] == "failed",
    );
    assert_eq!(value["result"]["status"], "failed");
    assert_eq!(backend.starts.load(Ordering::SeqCst), 0);
    let occurrence = rpc(
        &actor.handle,
        "daily.get",
        json!({"profile":"fixture","occurrence_id":value["result"]["occurrence_id"]}),
    );
    assert!(occurrence["attempts"][0]["started_at"].is_null());
    assert_eq!(occurrence["business_results"][0]["status"], "failed");
    wait(
        &actor.handle,
        "alert.list",
        json!({"active_only":true}),
        |value| {
            value.as_array().is_some_and(|values| {
                values
                    .iter()
                    .any(|value| value["kind"] == "daily_preparation_issue")
            })
        },
    );
    let logs = rpc(
        &actor.handle,
        "logs.list",
        json!({"channel":"profile:fixture","limit":100}),
    );
    assert!(
        logs["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["level"] == "error")
    );
    assert!(
        logs["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["channel"] == "profile:fixture")
    );
    let shared = rpc(
        &actor.handle,
        "logs.list",
        json!({"channel":"daemon","limit":100}),
    );
    assert!(
        shared["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["stage"] == "resources")
    );
    assert!(
        rpc(
            &actor.handle,
            "account.overview",
            json!({"profile":"fixture"})
        )["lastLogin"]
            .is_null()
    );
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}

#[test]
fn manual_reward_retry_keeps_frozen_scope_and_does_not_inherit_unselected_failure() {
    use planner_planning::daily::PreparedState;
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let now = timestamp(8);
    let mut store = Store::open(root.path()).unwrap();

    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "first", now + 10);
    let binding = manifest_binding(vec![
        configured(0, PreparedState::Ready),
        configured(1, PreparedState::Ready),
        reward(),
    ]);
    daily::prepared(&mut store, &row.id, "first", &binding, true, now + 10).unwrap();
    let failed = BusinessReport {
        tasks: vec![
            business("task:0", BusinessState::Completed, false),
            business("task:1", BusinessState::Failed, false),
            business("reward:activity", BusinessState::Failed, false),
        ],
        cancelled: false,
        recovery_required: false,
        orundum: None,
        outcome: None,
    };
    assert_eq!(
        daily::finished(&mut store, &row.id, "first", &failed, None, now + 11).unwrap(),
        Phase::Failed
    );
    let accepted = control(
        &mut store,
        &snapshot,
        root.path(),
        "daily.retry",
        json!({"profile":"fixture","idempotency_key":"reward-only","occurrence_id":row.id,"expected_revision":snapshot.revision,"task_ids":["reward:activity"],"expires_at":now+1000}),
        now + 12,
    );
    let operation = store
        .get(accepted["operation_id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    let retry = daily::get(
        &store,
        operation.result.as_ref().unwrap()["occurrence_id"]
            .as_str()
            .unwrap(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(retry.retry_of.as_deref(), Some(row.id.as_str()));
    assert_eq!(retry.business_manifest.len(), 3);
    assert!(retry.activity_scope.is_some());
    assert!(
        !retry
            .business
            .iter()
            .any(|business| business.id == "task:1")
    );
    begin(&mut store, &retry, root.path(), "manual", now + 12);
    let mut disappeared = reward();
    disappeared.state = PreparedState::Skipped {
        reason: "activity_expired".into(),
    };
    let retry_binding = manifest_binding(vec![disappeared]);
    daily::prepared(
        &mut store,
        &retry.id,
        "manual",
        &retry_binding,
        true,
        now + 12,
    )
    .unwrap();
    let report = BusinessReport {
        tasks: vec![Business {
            id: "reward:activity".into(),
            status: BusinessState::Skipped,
            evidence: vec![],
            retryable: false,
            reason: Some("activity_expired".into()),
        }],
        ..failed
    };
    assert_eq!(
        daily::finished(&mut store, &retry.id, "manual", &report, None, now + 13).unwrap(),
        Phase::Succeeded
    );
    assert_eq!(
        daily::get(&store, &row.id).unwrap().unwrap().phase,
        Phase::Failed
    );
    assert!(
        store
            .fact("maintenance.exemption", "latest")
            .unwrap()
            .is_none()
    );
}

#[test]
fn terminal_daily_payload_survives_restart_and_legacy_compaction() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let now = timestamp(4);
    let mut store = Store::open(root.path()).unwrap();

    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "archive-attempt", now + 10);
    let report = report(BusinessState::Completed, BusinessState::Completed);
    assert_eq!(
        daily::finished(
            &mut store,
            &row.id,
            "archive-attempt",
            &report,
            None,
            now + 11
        )
        .unwrap(),
        Phase::Succeeded
    );
    assert!(store.facts("daily.occurrence").unwrap().is_empty());
    assert!(store.facts("daily.active").unwrap().is_empty());
    assert!(store.facts("daily.gc").unwrap().is_empty());
    let archived = daily::get(&store, &row.id).unwrap().unwrap();
    assert_eq!(archived.business.len(), 2);
    assert!(archived.definition.frozen);
    let parent = row.operation_id.as_ref().unwrap();
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    assert!(store.current().unwrap().is_empty());
    assert_eq!(
        daily::get(&store, &row.id).unwrap().unwrap().business.len(),
        2
    );

    // Simulate an interruption between committing archive carrier and finishing daily.gc.
    store
        .put_fact("daily.occurrence", &row.id, None, json!(archived))
        .unwrap();
    store
        .put_fact("daily.gc", &row.id, None, json!({"operation_id": parent}))
        .unwrap();
    daily::recover(&mut store, now + 12).unwrap();
    assert!(store.current().unwrap().is_empty());
    assert!(store.facts("daily.occurrence").unwrap().is_empty());
    assert!(store.facts("daily.gc").unwrap().is_empty());
    assert!(
        daily::due(&mut store, Some(&snapshot), now + 13, false, false)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        daily::get(&store, &row.id).unwrap().unwrap().business.len(),
        2
    );
    assert_eq!(
        daily::finished(
            &mut store,
            &row.id,
            "archive-attempt",
            &report,
            None,
            now + 14
        )
        .unwrap(),
        Phase::Succeeded
    );
    assert_eq!(
        store
            .list(None, 10)
            .unwrap()
            .iter()
            .filter(|op| op.status.terminal())
            .count(),
        2
    );
}

#[test]
fn schedule_added_at_runtime_alerts_when_its_new_emulator_is_stopped() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let mut documents = current_documents("tasks=['rewards','fight']");
    documents.daemon = format!(
        "{}{}",
        planner_core::config::workspace::DEFAULT_CONFIG,
        timer("fixture", "daily", &["12:00"])
    );
    planner_core::config::publish_source(&path, &documents.encode().unwrap(), None).unwrap();
    let initial = timestamp(3);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(false),
        clock: AtomicI64::new(initial),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(true)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend.clone());
    documents.accounts.insert(
        "offline-fixture".into(),
        "name='offline-fixture'\nenabled=true\n[[schemes]]\nid='new-binding'\ntasks=['rewards']\n"
            .into(),
    );
    documents
        .daemon
        .push_str(&timer("offline-fixture", "new-binding", &["04:00"]));
    assert_eq!(
        rpc(
            &actor.handle,
            "config.replace",
            json!({"toml":documents.daemon, "profiles":documents.accounts})
        )["valid"],
        true
    );
    backend.clock.store(timestamp(4), Ordering::SeqCst);
    let alerts = wait(
        &actor.handle,
        "alert.list",
        json!({"profile":"offline-fixture","active_only":true}),
        |value| {
            value.as_array().is_some_and(|alerts| {
                alerts
                    .iter()
                    .any(|alert| alert["diagnostic"]["kind"] == "emulator_not_running")
            })
        },
    );
    let alert = alerts
        .as_array()
        .unwrap()
        .iter()
        .find(|alert| alert["diagnostic"]["kind"] == "emulator_not_running")
        .unwrap();
    let occurrence = rpc(
        &actor.handle,
        "daily.get",
        json!({
            "profile":"offline-fixture","occurrence_id":alert["occurrence_id"]
        }),
    );
    assert_eq!(occurrence["status"], "not_running");
    let logs = rpc(
        &actor.handle,
        "logs.list",
        json!({"channel":"profile:offline-fixture","limit":100}),
    );
    assert!(logs["entries"].as_array().unwrap().iter().any(|entry| {
        entry["level"] == "warning" && entry["message"].as_str().unwrap().contains("模拟器未运行")
    }));

    let requests = backend.requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.occurrence.profile == "offline-fixture")
            .count(),
        1
    );
    drop(requests);
    assert_eq!(backend.starts.load(Ordering::SeqCst), 0);
    let _ = rpc(&actor.handle, "daemon.stop", json!({}));
    actor.join.join().unwrap();
}

#[test]
fn mall_retries_skip_only_proven_actions_for_that_account_and_game_day() {
    use planner_execution::{EvidenceRef, ExecutionOutcome, ExecutionStatus, LedgerEvent};
    use planner_planning::daily::CoreTask;
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let reset = timestamp(4);
    let proof = |at: i64| EvidenceRef {
        log: "callbacks.jsonl".into(),
        line: 2,
        observed_at_ms: at as u64 * 1000,
    };
    let visit = |at| LedgerEvent::FriendVisitCompleted {
        observed_at_ms: proof(at).observed_at_ms,
        evidence: vec![proof(at)],
    };
    let battle = proof(reset - 1);
    let outcome = ExecutionOutcome {
        attempt_id: "partial".into(),
        status: ExecutionStatus::Failed,
        businesses: vec![],
        ledger: vec![
            LedgerEvent::CreditFightCompleted {
                observed_at_ms: battle.observed_at_ms,
                evidence: vec![battle],
            },
            visit(reset),
            visit(reset - 1),
        ],
        callback_logs: vec![],
        interrupted_businesses: vec![],
        reason: None,
    };
    let changes =
        planner_daemon::ledger::changes(&store, "alpha", "partial", &outcome, reset + 30).unwrap();
    store.commit_control(&changes, &[], &[]).unwrap();
    drop(store);
    let store = Store::open(root.path()).unwrap();
    let mall = CoreTask {
        business_id: "credit".into(),
        name: "Mall".into(),
        task_type: "Mall".into(),
        params: [
            ("credit_fight".into(), json!(true)),
            ("shopping".into(), json!(true)),
        ]
        .into(),
    };
    for (profile, day, do_fight, do_visit) in [
        ("alpha", "2026-11-13", false, true),
        ("alpha", "2026-11-14", true, false),
        ("alpha", "2026-11-15", true, true),
        ("beta", "2026-11-14", true, true),
    ] {
        let facts = planner_daemon::ledger::preparation_facts(&store, profile).unwrap();
        let mut tasks = [mall.clone(), mall.clone()];
        facts.apply_daily_mall_limits(day, &mut tasks);
        assert_eq!(tasks[0].params["credit_fight"], do_fight);
        // Absence preserves Core's default of visiting friends.
        assert_eq!(
            tasks[0].params.get("visit_friends"),
            if do_visit {
                None
            } else {
                Some(&Value::Bool(false))
            }
        );
        assert_eq!(tasks[1].params["visit_friends"], false);
        assert_eq!(tasks[1].params["credit_fight"], false);
        assert!(tasks.iter().all(|task| task.params["shopping"] == true));
    }
}

#[test]
fn credit_fight_retains_only_latest_completion_and_never_regresses() {
    use planner_execution::{EvidenceRef, ExecutionOutcome, ExecutionStatus, LedgerEvent};
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let now = timestamp(5);
    let outcome = |attempt: &str, dates: &[i64]| ExecutionOutcome {
        attempt_id: attempt.into(),
        status: ExecutionStatus::Finished,
        businesses: vec![],
        ledger: dates
            .iter()
            .map(|date| LedgerEvent::CreditFightCompleted {
                observed_at_ms: *date as u64 * 1000,
                evidence: vec![EvidenceRef {
                    log: "callbacks.jsonl".into(),
                    line: 1,
                    observed_at_ms: *date as u64 * 1000,
                }],
            })
            .collect(),
        callback_logs: vec![],
        interrupted_businesses: vec![],
        reason: None,
    };
    let first = outcome("latest", &[now + 86400, now]);
    let changes =
        planner_daemon::ledger::changes(&store, "fixture", "latest", &first, now).unwrap();
    store.commit_control(&changes, &[], &[]).unwrap();
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    let old = outcome("old", &[now]);
    let changes = planner_daemon::ledger::changes(&store, "fixture", "old", &old, now).unwrap();
    store.commit_control(&changes, &[], &[]).unwrap();
    let facts = store.facts("ledger.credit_fight").unwrap();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0].0, "fixture");
    assert_eq!(facts[0].1.value["last_completed_game_day"], "2026-11-15");
    assert!(facts[0].1.value.get("evidence").is_none());
}

#[test]
fn exited_unknown_business_retries_three_times_then_alerts_without_blocking_next_run() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    let row = reservation(&mut store, &snapshot, root.path(), now);
    let mut at = now + 10;
    for number in 0..4 {
        let id = format!("unknown-{number}");
        let current = daily::get(&store, &row.id).unwrap().unwrap();
        begin(&mut store, &current, root.path(), &id, at);
        daily::dispatched(&mut store, &row.id, &id, at + 1, Some(&snapshot)).unwrap();
        let mut result = if number == 0 {
            report(BusinessState::Completed, BusinessState::Unknown)
        } else {
            let mut result = report(BusinessState::Completed, BusinessState::Unknown);
            result.tasks.remove(0);
            result
        };
        result.recovery_required = true;
        let phase =
            daily::finished_after_exit(&mut store, &row.id, &id, &result, None, at + 2).unwrap();
        let updated = daily::get(&store, &row.id).unwrap().unwrap();
        assert_eq!(updated.business[0].status, BusinessState::Completed);
        assert_eq!(updated.business[1].status, BusinessState::Unknown);
        assert!(store.get(&id).unwrap().unwrap().status.terminal());
        assert_eq!(
            phase,
            if number < 3 {
                Phase::RetryWaiting
            } else {
                Phase::Failed
            }
        );
        if number < 3 {
            at = updated.due_at;
        }
    }
    assert!(store.fact("daily.active", &row.id).unwrap().is_none());
    let alerts: Vec<_> = store
        .take_alerts()
        .into_iter()
        .filter(|event| event.kind == "alert" && event.data["kind"] == "daily_failed")
        .collect();
    assert_eq!(alerts.len(), 1);
    assert_eq!(alerts[0].data["retry_number"], 3);
    control(
        &mut store,
        &snapshot,
        root.path(),
        "daily.run",
        json!({"profile":"fixture","idempotency_key":"next-run","schedule_id":"daily","expires_at":at+1000}),
        at + 3,
    );
    assert!(
        daily::due(&mut store, Some(&snapshot), at + 3, false, false)
            .unwrap()
            .iter()
            .any(|next| next.profile == "fixture" && next.id != row.id)
    );
}

#[test]
fn confirmed_dead_executor_after_restart_ends_old_run_and_preserves_unknown_evidence() {
    let root = tempfile::tempdir().unwrap();
    let snapshot = config(root.path());
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "old-executor", now + 10);
    daily::dispatched(
        &mut store,
        &row.id,
        "old-executor",
        now + 11,
        Some(&snapshot),
    )
    .unwrap();
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    daily::recover(&mut store, now + 12).unwrap();
    daily::recovered_after_exit(&mut store, &row.id, "old-executor", now + 13).unwrap();
    assert_eq!(
        daily::get(&store, &row.id).unwrap().unwrap().phase,
        Phase::Failed
    );
    assert_eq!(
        store.get("old-executor").unwrap().unwrap().status,
        Status::Failed
    );
    assert!(store.fact("daily.active", &row.id).unwrap().is_none());
}

#[test]
fn startup_kills_old_executor_and_releases_daily_ownership_without_manual_recovery() {
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut child = Child(
        std::process::Command::new("powershell.exe")
            .args(["-Command", "Start-Sleep -Seconds 60"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let created_at = planner_daemon::security::pid_started_at(child.0.id()).unwrap();
    let root = tempfile::tempdir().unwrap();
    publish_config(root.path());
    let snapshot = Snapshot::load(&root.path().join("config.toml")).unwrap();
    let now = timestamp(3);
    let mut store = Store::open(&root.path().join("daemon/state")).unwrap();

    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(
        &mut store,
        &row,
        root.path(),
        "interrupted-executor",
        now + 10,
    );
    daily::dispatched(
        &mut store,
        &row.id,
        "interrupted-executor",
        now + 11,
        Some(&snapshot),
    )
    .unwrap();
    store
        .put_fact(
            "worker",
            "interrupted-executor",
            None,
            json!({
                "pid":child.0.id(),"attempt_id":"interrupted-executor","created_at":created_at,
                "executable":std::env::current_exe().unwrap(),
            }),
        )
        .unwrap();
    drop(store);
    let backend = Arc::new(Backend {
        no_worker: AtomicBool::new(false),
        clock: AtomicI64::new(now + 12),
        gate: AtomicBool::new(false),
        complete: Arc::new(AtomicBool::new(false)),
        requests: Mutex::new(vec![]),
        starts: AtomicUsize::new(0),
        signals: Default::default(),
    });
    let actor = start_actor(root.path(), backend);
    let terminal = wait(
        &actor.handle,
        "operation.get",
        json!({"operation_id":row.operation_id.unwrap()}),
        |value| value["status"] == "failed",
    );
    assert_eq!(terminal["result"]["status"], "failed");
    assert!(!planner_daemon::security::process_alive(child.0.id(), &created_at).unwrap());
    assert!(child.0.try_wait().unwrap().is_some());
    rpc(&actor.handle, "daemon.stop", json!({}));
    assert_eq!(actor.join.join().unwrap(), 0);
}

#[test]
fn cleanup_does_not_kill_a_process_that_reused_the_persisted_pid() {
    let pid = std::process::id();
    let creation = planner_daemon::security::pid_started_at(pid).unwrap();
    assert!(planner_daemon::security::stop_process(pid, "2000-01-01T00:00:00Z").unwrap());
    assert!(planner_daemon::security::process_alive(pid, &creation).unwrap());
}

#[test]
fn rerun_completions_survive_restart_and_are_account_and_window_scoped() {
    use planner_execution::{EvidenceRef, ExecutionOutcome, ExecutionStatus, LedgerEvent};
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let make = |start, stage: &str, raid| LedgerEvent::ReopenStageCompleted {
        activity_id: "rerun".into(),
        stage_id: stage.into(),
        is_raid: raid,
        available_from: start,
        available_until: 3000,
        evidence: vec![EvidenceRef {
            log: "callbacks.jsonl".into(),
            line: 1,
            observed_at_ms: 2000000,
        }],
    };
    let outcome = ExecutionOutcome {
        attempt_id: "attempt".into(),
        status: ExecutionStatus::Failed,
        businesses: vec![],
        ledger: vec![
            make(1000, "normal10", false),
            make(1000, "ex8", true),
            make(1500, "normal10", false),
        ],
        callback_logs: vec![],
        interrupted_businesses: vec![],
        reason: Some("later task failed".into()),
    };
    let changes =
        planner_daemon::ledger::changes(&store, "alpha", "attempt", &outcome, 2000).unwrap();
    store.commit_control(&changes, &[], &[]).unwrap();
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.facts("ledger.reopen").unwrap().len(), 3);
    assert_eq!(
        planner_daemon::ledger::preparation_facts(&store, "alpha")
            .unwrap()
            .reopen_runs
            .len(),
        3
    );
    assert!(
        planner_daemon::ledger::preparation_facts(&store, "other")
            .unwrap()
            .reopen_runs
            .is_empty()
    );
    assert!(
        planner_daemon::ledger::preparation_facts(&store, "alpha")
            .unwrap()
            .completed
            .is_empty()
    );
    let mut invalid = outcome;
    invalid.ledger = vec![make(2500, "normal10", false)];
    assert!(planner_daemon::ledger::changes(&store, "alpha", "attempt", &invalid, 2000).is_err());
}

#[test]
fn rejected_orundum_request_is_archived_and_cannot_activate_on_later_stock() {
    use planner_planning::daily::{AdmittedBusiness, BusinessKind, BusinessScope, PreparedState};
    let root = tempfile::tempdir().unwrap();
    let snapshot = expert_config(root.path(), "['infrast','fight']");
    let mut store = Store::open(root.path()).unwrap();

    let now = timestamp(4);
    control(
        &mut store,
        &snapshot,
        root.path(),
        "infrast.orundum.request",
        json!({"profile":"fixture","idempotency_key":"entry"}),
        now,
    );
    let intent = daily::intent(&store, "fixture").unwrap().unwrap();
    let row = reservation(&mut store, &snapshot, root.path(), now);
    begin(&mut store, &row, root.path(), "attempt", now + 10);
    let binding = Binding {
        activity_lifetimes: vec![],
        profile: "fixture".into(),
        emulator_name: "fixture".into(),
        dependencies: vec![],
        asset_dependencies: vec![],
        executor_request: None,
        spec: None,
        activity_scope: vec![],
        diagnostics: vec![],
        business_manifest: vec![AdmittedBusiness {
            id: "task:0".into(),
            dependencies: vec![],
            kind: BusinessKind::Configured {
                task_index: 0,
                task_type: "Infrast".into(),
            },
            scope: BusinessScope::Occurrence,
            state: PreparedState::Failed {
                reason: format!(
                    "orundum_entry_rejected:{}:orundum_entry_materials_insufficient",
                    intent.intent_id
                ),
            },
        }],
    };
    daily::prepared(&mut store, &row.id, "attempt", &binding, true, now + 11).unwrap();
    assert!(daily::intent(&store, "fixture").unwrap().is_none());
    assert_eq!(
        store
            .fact("daily.intent.history", &intent.intent_id)
            .unwrap()
            .unwrap()
            .value["status"],
        "rejected"
    );
    drop(store);
    let store = Store::open(root.path()).unwrap();
    assert!(daily::intent(&store, "fixture").unwrap().is_none());
}

fn timer(account: &str, scheme: &str, times: &[&str]) -> String {
    format!(
        "\n[[planning.schedules]]\nid='{account}-timer'\nemulator='{account}'\nenabled=true\ntimes={times:?}\nmembers=[{{account='{account}',scheme='{scheme}'}}]\n"
    )
}

fn current_documents(scheme: &str) -> Documents {
    Documents {
        daemon: format!("{}{}", planner_core::config::workspace::DEFAULT_CONFIG, timer("fixture", "daily", &["04:00", "12:00"])),
        accounts: [("fixture".into(), format!("name='fixture'\nenabled=true\n[fight]\nannihilation=false\n[[schemes]]\nid='daily'\n{scheme}\n"))].into(),
    }
}
fn publish_config(root: &Path) {
    planner_core::config::publish_source(
        &root.join("config.toml"),
        &current_documents("tasks=['rewards','fight']")
            .encode()
            .unwrap(),
        None,
    )
    .unwrap();
}

fn shared_documents(timer: &str) -> Documents {
    let mut documents = Documents {
        daemon: support::daemon_config(&format!(
            r#"
[[planning.queues]]
id = "team"
accounts = ["b", "c", "a"]
rounds = 2
[[planning.schedules]]
id = "team"
emulator = "Shared"
queue = "team"
members = [{{account="b",scheme="daily"}}, {{account="c",scheme="daily"}}, {{account="a",scheme="daily"}}]
{timer}
"#
        )),
        accounts: Default::default(),
    };
    for name in &["a", "b", "c"] {
        documents.accounts.insert((*name).into(), format!(
            "name='{name}'\nenabled=true\nemulator='Shared'\n[infrast]\nfile='invalid.json'\n[[schemes]]\nid='daily'\ntasks=['infrast','fight']\n[schemes.fight]\nannihilation=false\n"));
    }
    documents
}

#[test]
fn shared_daily_dispatches_three_bases_then_remaining_work_across_store_reopens() {
    use planner_planning::daily::{AdmittedBusiness, BusinessKind, BusinessScope, PreparedState};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config.toml");
    let documents = shared_documents("");
    let snapshot = Snapshot::parse(&documents.encode().unwrap(), &path).unwrap();
    let now = timestamp(12);
    let mut store = Store::open(temp.path()).unwrap();
    let params = json!({"queue_id":"team","idempotency_key":"test-team","not_before":now+1,"expires_at":now+3600});
    let batch = daily::queue::run(&mut store, &snapshot, temp.path(), params.clone(), now).unwrap();
    assert_eq!(
        daily::queue::run(&mut store, &snapshot, temp.path(), params, now).unwrap(),
        batch
    );
    let expected_order = [
        ("b", 0),
        ("c", 0),
        ("a", 0),
        ("b", 0),
        ("c", 0),
        ("b", 0),
        ("b", 1),
        ("c", 1),
        ("a", 1),
        ("c", 1),
    ];
    for (n, (expected, index)) in expected_order.into_iter().enumerate() {
        let at = now + n as i64 * 5 + 1;
        let view =
            daily::queue::get_batch(&store, json!({"batch_id":batch["operation_id"]}), at).unwrap();
        assert_eq!(view["steps"][0]["profile"], expected);
        assert_eq!(
            view["steps"][0]["round"],
            if index == 0 { "infrast" } else { "remaining" }
        );
        assert_eq!(view["members"].as_array().unwrap().len(), 3);
        let row = daily::due(&mut store, Some(&snapshot), at, false, false)
            .unwrap()
            .remove(0);
        assert_eq!(row.profile, expected);
        let attempt = format!("a{n}");
        let mut binding = manifest_binding(vec![]);
        binding.profile.clone_from(&row.profile);
        binding.emulator_name = "Shared".into();
        let request = daily::begin(
            &mut store,
            &row,
            &attempt,
            &binding,
            &temp.path().join(&attempt),
            at,
        )
        .unwrap();
        let id = format!("task:{index}");
        let tasks = &request.occurrence.definition.schedule.tasks;
        assert_eq!(tasks.iter().filter(|t| t.enabled).count(), 1);
        assert!(tasks[index].enabled);
        let mut manifest = vec![AdmittedBusiness {
            id: id.clone(),
            kind: BusinessKind::Configured {
                task_index: index,
                task_type: tasks[index].task_type.clone(),
            },
            scope: BusinessScope::Occurrence,
            state: PreparedState::Ready,
            dependencies: vec![],
        }];
        if index == 1 && row.retry_number == 0 {
            manifest.push(reward());
        }
        binding.business_manifest = manifest;
        daily::prepared(&mut store, &row.id, &attempt, &binding, true, at).unwrap();
        assert!(daily::dispatched(&mut store, &row.id, &attempt, at, Some(&snapshot)).unwrap());
        let retry = matches!(n, 0 | 1 | 3 | 7);
        let status = if retry {
            BusinessState::Failed
        } else if n == 2 {
            BusinessState::Skipped
        } else {
            BusinessState::Completed
        };
        let mut results = vec![business(&id, status, retry)];
        if index == 1 && row.retry_number == 0 {
            results.push(business("reward:activity", BusinessState::Completed, false));
        }
        let report = BusinessReport {
            tasks: results,
            outcome: None,
            orundum: None,
            cancelled: false,
            recovery_required: false,
        };
        let phase =
            daily::finished_after_exit(&mut store, &row.id, &attempt, &report, None, at + 1)
                .unwrap();
        let saved = daily::get(&store, &row.id).unwrap().unwrap();
        if retry {
            assert_eq!(phase, Phase::RetryWaiting);
            assert_eq!(saved.due_at, at + 1);
        } else if index == 0 {
            assert_eq!(phase, Phase::Pending);
            assert!(saved.finished_at.is_none());
            assert_eq!(saved.retry_number, 0);
        } else {
            assert_eq!(phase, Phase::Succeeded);
            assert_eq!(saved.business.len(), 3);
            assert_eq!(saved.attempts[0].round.as_deref(), Some("infrast"));
        }
        drop(store);
        store = Store::open(temp.path()).unwrap();
        daily::recover(&mut store, at + 1).unwrap();
    }
    assert!(
        daily::due(&mut store, Some(&snapshot), now + 100, false, false)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn renaming_a_fired_timetable_keeps_its_clock_and_frozen_batch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut docs = shared_documents("enabled=true\ntimes=['12:00','13:00']");
    let original =
        planner_core::config::publish_source(&path, &docs.encode().unwrap(), None).unwrap();
    let mut store = Store::open_workspace(dir.path()).unwrap();
    let noon = timestamp(12);
    daily::advance(&mut store, Some(&original), noon).unwrap();
    let before = daily::rows(&store).unwrap();
    assert_eq!(before.len(), 3);

    let mut planning = docs.planning().unwrap();
    planning.schedules[0].id = "完整日常".into();
    docs.set_planning(&planning).unwrap();
    let updated = Snapshot::from_documents(&docs, &path).unwrap();
    let renames = [("team".into(), "完整日常".into())].into();
    store
        .rename_schedules(&path, &updated, &original.revision, &renames)
        .unwrap();
    drop(store);
    let mut store = Store::open_workspace(dir.path()).unwrap();
    assert!(
        store
            .fact("planning.last_trigger", "team")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .fact("planning.last_trigger", "完整日常")
            .unwrap()
            .unwrap()
            .value,
        noon
    );
    daily::advance(&mut store, Some(&updated), noon).unwrap();
    let after = daily::rows(&store).unwrap();
    assert_eq!(after.len(), before.len());
    for row in after {
        assert!(
            before
                .iter()
                .any(|old| old.id == row.id && old.revision == row.revision)
        );
    }
    daily::advance(&mut store, Some(&updated), timestamp(13)).unwrap();
    assert_eq!(
        store
            .fact("planning.last_trigger", "完整日常")
            .unwrap()
            .unwrap()
            .value,
        timestamp(13)
    );
    assert_eq!(daily::rows(&store).unwrap().len(), 6);
}

#[test]
fn queue_timer_claims_only_once_and_cancelled_head_yields_immediately() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let docs = shared_documents("enabled=true\ntimes=['12:00']");
    let snapshot = Snapshot::parse(&docs.encode().unwrap(), &path).unwrap();
    let now = timestamp(12);
    let mut store = Store::open(root.path()).unwrap();
    daily::advance(&mut store, Some(&snapshot), now - 30).unwrap();
    assert_eq!(
        daily::next_wake(&store, Some(&snapshot), now - 30).unwrap(),
        Some(now)
    );
    daily::advance(&mut store, Some(&snapshot), now).unwrap();
    let rows = daily::rows(&store).unwrap();
    assert_eq!(rows.len(), 3);
    let ready = daily::due(&mut store, Some(&snapshot), now, false, false).unwrap();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].profile, "b");
    daily::cancel(&mut store, ready[0].operation_id.as_deref().unwrap(), now).unwrap();
    let ready = daily::due(&mut store, Some(&snapshot), now, false, false).unwrap();
    assert_eq!(
        ready.iter().map(|r| r.profile.as_str()).collect::<Vec<_>>(),
        ["c"]
    );
    daily::advance(&mut store, Some(&snapshot), now).unwrap();
    // An unrelated configuration revision at the trigger instant cannot enqueue it twice.
    let mut updated = docs.clone();
    updated.daemon.push_str("# unrelated edit\n");
    let revised = Snapshot::parse(&updated.encode().unwrap(), &path).unwrap();
    daily::advance(&mut store, Some(&revised), now).unwrap();
    assert_eq!(daily::rows(&store).unwrap().len(), 3);
    let due = daily::due(&mut store, Some(&revised), now, false, false).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].profile, "c");
    let reply = control(
        &mut store,
        &revised,
        root.path(),
        "daily.run",
        json!({"profile":"b","inline":{"id":"once","tasks":["credit"]},"idempotency_key":"separate","expires_at":now+7200}),
        now,
    );
    assert_eq!(reply["accepted"], true);
}

#[test]
fn exhausted_base_retries_release_other_work_and_preserve_base_failure() {
    let root = tempfile::tempdir().unwrap();
    let docs = shared_documents("");
    let snapshot =
        Snapshot::parse(&docs.encode().unwrap(), &root.path().join("config.toml")).unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let at = timestamp(12);
    let ack = daily::queue::run(
        &mut store,
        &snapshot,
        root.path(),
        json!({"queue_id":"team","idempotency_key":"failed-base","expires_at":at+3600}),
        at,
    )
    .unwrap();
    let members =
        daily::queue::get_batch(&store, json!({"batch_id":ack["operation_id"]}), at).unwrap();
    for member in members["members"].as_array().unwrap().iter().skip(1) {
        daily::cancel(&mut store, member["operation_id"].as_str().unwrap(), at).unwrap();
    }
    for n in 0..5 {
        let row = daily::due(&mut store, Some(&snapshot), at, false, false)
            .unwrap()
            .remove(0);
        let id = format!("attempt-{n}");
        let mut binding = manifest_binding(vec![]);
        binding.profile.clone_from(&row.profile);
        binding.emulator_name = "Shared".into();
        let request =
            daily::begin(&mut store, &row, &id, &binding, &root.path().join(&id), at).unwrap();
        let ids = &request.occurrence.selected_ids;
        assert_eq!(ids, if n < 4 { &["task:0"] } else { &["task:1"] });
        let report = BusinessReport {
            tasks: vec![business(
                &ids[0],
                if n < 4 {
                    BusinessState::Failed
                } else {
                    BusinessState::Completed
                },
                true,
            )],
            cancelled: false,
            recovery_required: false,
            orundum: None,
            outcome: None,
        };
        let phase =
            daily::finished_after_exit(&mut store, &row.id, &id, &report, None, at).unwrap();
        assert_eq!(
            phase,
            match n {
                0..=2 => Phase::RetryWaiting,
                3 => Phase::Pending,
                _ => Phase::Failed,
            }
        );
        if n == 4 {
            let saved = daily::get(&store, &row.id).unwrap().unwrap();
            assert_eq!(saved.business[0].status, BusinessState::Failed);
            assert_eq!(saved.business[1].status, BusinessState::Completed);
            assert_eq!(saved.attempts[3].status, Phase::Failed);
            assert_eq!(saved.attempts[4].status, Phase::Succeeded);
        }
    }
    assert!(
        daily::due(&mut store, Some(&snapshot), at, false, false)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn reused_queue_admits_only_the_selected_schedule_and_freezes_its_device() {
    let root = tempfile::tempdir().unwrap();
    let mut docs = shared_documents("enabled=true\ntimes=['07:00']");
    let mut plan = docs.planning().unwrap();
    let mut night = plan.schedules[0].clone();
    night.id = "night".into();
    night.emulator = "Other".into();
    night.times = vec!["19:00".into()];
    night.members.retain(|m| m.account == "a");
    plan.schedules.push(night);
    docs.set_planning(&plan).unwrap();
    let snapshot =
        Snapshot::parse(&docs.encode().unwrap(), &root.path().join("config.toml")).unwrap();
    let now = timestamp(7);
    let mut store = Store::open(root.path()).unwrap();
    daily::advance(&mut store, Some(&snapshot), now).unwrap();
    daily::advance(&mut store, Some(&snapshot), now).unwrap();
    let rows = daily::rows(&store).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter()
            .all(|r| r.definition.profile.as_ref().unwrap().emulator_name() == "Shared")
    );
    let at = timestamp(19);
    daily::advance(&mut store, Some(&snapshot), at).unwrap();
    let rows = daily::rows(&store).unwrap();
    let evening: Vec<_> = rows.iter().filter(|r| r.scheduled_at == at).collect();
    assert_eq!(evening.len(), 1);
    assert_eq!(evening[0].profile, "a");
    assert_eq!(
        evening[0]
            .definition
            .profile
            .as_ref()
            .unwrap()
            .emulator_name(),
        "Other"
    );
    assert!(
        daily::due(&mut store, Some(&snapshot), at, false, false)
            .unwrap()
            .iter()
            .any(|r| r.id == evening[0].id)
    );
    assert!(
        daily::queue::run(
            &mut store,
            &snapshot,
            root.path(),
            json!({"queue_id":"team","idempotency_key":"ambiguous","expires_at":at+3600}),
            at
        )
        .is_err()
    );
    let params = json!({"schedule_id":"night","idempotency_key":"night-once","expires_at":at+3600});
    let first = daily::queue::run_batch(
        &mut store,
        &snapshot,
        root.path(),
        "schedule.run",
        params.clone(),
        at,
    )
    .unwrap();
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    assert_eq!(
        daily::queue::run_batch(
            &mut store,
            &snapshot,
            root.path(),
            "schedule.run",
            params,
            at
        )
        .unwrap(),
        first
    );
    let batch =
        daily::queue::get_batch(&store, json!({"batch_id":first["operation_id"]}), at).unwrap();
    assert_eq!(batch["queue_id"], "team");
    assert_eq!(batch["schedule_id"], "night");
    assert_eq!(batch["members"].as_array().unwrap().len(), 1);
    assert_eq!(batch["members"][0]["scheme"], "daily");
}

#[test]
fn one_round_preserves_whole_schemes_and_the_same_accounts_assignment_order() {
    let root = tempfile::tempdir().unwrap();
    let mut docs = shared_documents("");
    let mut plan = docs.planning().unwrap();
    plan.queues[0].rounds = 1;
    plan.schedules[0].members.retain(|m| m.account != "c");
    docs.accounts
        .get_mut("b")
        .unwrap()
        .push_str("\n[[schemes]]\nid='extra'\ntasks=['credit']\n");
    plan.schedules[0]
        .members
        .push(planner_core::config::workspace::planning::Assignment {
            account: "b".into(),
            scheme: "extra".into(),
        });
    docs.set_planning(&plan).unwrap();
    let snapshot =
        Snapshot::parse(&docs.encode().unwrap(), &root.path().join("config.toml")).unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let at = timestamp(7);
    let ack = daily::queue::run_batch(
        &mut store,
        &snapshot,
        root.path(),
        "schedule.run",
        json!({"schedule_id":"team","idempotency_key":"one","expires_at":at+3600}),
        at,
    )
    .unwrap();
    let batch =
        daily::queue::get_batch(&store, json!({"batch_id":ack["operation_id"]}), at).unwrap();
    assert_eq!(
        batch["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (
                m["profile"].as_str().unwrap(),
                m["scheme"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        [("b", "daily"), ("b", "extra"), ("a", "daily")]
    );
    let row = daily::due(&mut store, Some(&snapshot), at, false, false)
        .unwrap()
        .remove(0);
    let started = begin(&mut store, &row, root.path(), "whole-scheme", at);
    assert_eq!(started.occurrence.selected_ids, ["task:0", "task:1"]);
    assert_eq!(started.occurrence.round, daily::DailyRound::Full);
}

#[test]
fn changing_the_run_mode_at_the_trigger_instant_preserves_one_due_admission() {
    for queued_first in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let mut docs = shared_documents("enabled=true\ntimes=['07:00']");
        let mut plan = docs.planning().unwrap();
        plan.schedules[0].members.truncate(1);
        let mut store = Store::open(root.path()).unwrap();
        let at = timestamp(7);
        for queued in [queued_first, !queued_first] {
            plan.schedules[0].queue = queued.then(|| "team".to_string());
            docs.set_planning(&plan).unwrap();
            let snapshot = Snapshot::parse(&docs.encode().unwrap(), &path).unwrap();
            daily::advance(&mut store, Some(&snapshot), at).unwrap();
            assert_eq!(daily::rows(&store).unwrap().len(), 1);
            assert_eq!(
                daily::due(&mut store, Some(&snapshot), at, false, false)
                    .unwrap()
                    .len(),
                1
            );
        }
    }
}

#[test]
fn periodic_two_round_queue_recovers_if_round_one_frozen_file_was_removed() {
    let root = tempfile::tempdir().unwrap();
    let plan_file = root.path().join("infrast.json");
    std::fs::write(&plan_file, "{\"plans\":[]}").unwrap();
    let path = root.path().join("config.toml");
    let mut docs = shared_documents("enabled=true\ntimes=['07:00']");
    let mut plan = docs.planning().unwrap();
    plan.schedules[0].members.truncate(1);
    let escaped = plan_file.to_string_lossy().replace('\\', "\\\\");
    let account_b = docs.accounts.get_mut("b").unwrap();
    *account_b = account_b.replace("file='invalid.json'", &format!("file='{escaped}'"));
    docs.set_planning(&plan).unwrap();
    let snapshot = Snapshot::parse(&docs.encode().unwrap(), &path).unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let at = timestamp(7);
    daily::advance(&mut store, Some(&snapshot), at).unwrap();

    let row = daily::due(&mut store, Some(&snapshot), at, false, false)
        .unwrap()
        .remove(0);
    // Simulate round 1 freezing into a temporary work dir that gets removed on success.
    let work_r1 = root.path().join("work/attempt-r1");
    let started_r1 = daily::begin(
        &mut store,
        &row,
        "attempt-r1",
        &Binding {
            activity_lifetimes: vec![],
            asset_dependencies: Vec::new(),
            executor_request: None,
            business_manifest: Vec::new(),
            activity_scope: Vec::new(),
            diagnostics: Vec::new(),
            profile: row.profile.clone(),
            emulator_name: "emu".into(),
            dependencies: vec![],
            spec: None,
        },
        &work_r1,
        at,
    )
    .unwrap();
    assert!(matches!(
        started_r1.occurrence.round,
        daily::DailyRound::Infrast { .. }
    ));
    assert!(!started_r1.occurrence.definition.files.is_empty());
    daily::dispatched(
        &mut store,
        &started_r1.occurrence.id,
        "attempt-r1",
        at + 1,
        Some(&snapshot),
    )
    .unwrap();
    let r1_report = BusinessReport {
        tasks: vec![Business {
            id: "task:0".into(),
            status: BusinessState::Completed,
            evidence: vec!["ok".into()],
            retryable: false,
            reason: None,
        }],
        cancelled: false,
        recovery_required: false,
        orundum: None,
        outcome: None,
    };
    daily::finished(
        &mut store,
        &started_r1.occurrence.id,
        "attempt-r1",
        &r1_report,
        None,
        at + 60,
    )
    .unwrap();
    // Delete round 1's work dir (including its daily-files) before round 2 begins.
    std::fs::remove_dir_all(&work_r1).unwrap();

    let row_r2 = daily::due(&mut store, Some(&snapshot), at + 120, false, false)
        .unwrap()
        .remove(0);
    assert_eq!(row_r2.round, daily::DailyRound::Remaining);
    let freeze_r2 =
        planner_daemon::retention::daily_inputs_root(root.path(), &row_r2.id).join("attempt-r2");
    let started_r2 = daily::begin(
        &mut store,
        &row_r2,
        "attempt-r2",
        &Binding {
            activity_lifetimes: vec![],
            asset_dependencies: Vec::new(),
            executor_request: None,
            business_manifest: Vec::new(),
            activity_scope: Vec::new(),
            diagnostics: Vec::new(),
            profile: row_r2.profile.clone(),
            emulator_name: "emu".into(),
            dependencies: vec![],
            spec: None,
        },
        &freeze_r2,
        at + 120,
    )
    .unwrap();
    assert_eq!(started_r2.occurrence.round, daily::DailyRound::Remaining);
    assert!(freeze_r2.join("daily-files/0.data").is_file());
}
