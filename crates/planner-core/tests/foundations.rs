use chrono::{TimeZone, Utc};
use planner_core::{
    config::{
        self, Snapshot,
        workspace::{DEFAULT_CONFIG, Documents},
    },
    state::{Request, Status, Store},
    time::game_day,
};
use serde_json::json;
use std::fs;

const DAEMON: &str = DEFAULT_CONFIG;
const MINIMAL: &str = "name='test'\n";
fn request(revision: String) -> Request {
    Request {
        action: "daily.run".into(),
        profile: Some("test".into()),
        idempotency_key: "test-key".into(),
        config_revision: revision,
        params: json!({"tasks": ["Award"]}),
        latest_start_at: Some(200),
    }
}
#[test]
fn strict_config_safe_defaults_and_relative_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let snapshot = workspace_snapshot(DAEMON, MINIMAL, &path).unwrap();
    assert!(!snapshot.config.profiles[0].enabled);
    assert!(!snapshot.config.game_update.enabled);
    assert_eq!(
        snapshot.config.maa_core.directory,
        dir.path().join("runtimes")
    );
    assert!(snapshot.config.schedules.is_empty());
    for invalid in [
        "name='test'\nunknown=1",
        "name='test'\nenabled='yes'",
        "name='admin'",
        "name='test'\nauth='../secret'",
    ] {
        assert!(
            workspace_snapshot(DAEMON, invalid, &path).is_err(),
            "accepted {invalid}"
        );
    }
    for invalid in ["unknown=1", "mumu=''", "touch_mode='bad'"] {
        assert!(workspace_snapshot(&format!("{invalid}\n{DAEMON}"), MINIMAL, &path).is_err());
    }
}
#[test]
fn validates_schedules_and_rejects_unknown_task_fields() {
    let scheme = "name='test'\n[[schemes]]\nid='run'\ntasks=['rewards']";
    let daemon = format!(
        "{DAEMON}\n[[planning.schedules]]\nid='morning'\nemulator='test'\nmembers=[{{account='test',scheme='run'}}]\ntimes=['04:00']"
    );
    let path = std::path::Path::new("config.toml");
    assert!(workspace_snapshot(&daemon, scheme, path).is_ok());
    for changed in [
        daemon.replace("04:00", "24:00"),
        daemon.replace("account='test'", "account='absent'"),
        daemon.replace("['04:00']", "['04:00','04:00']"),
    ] {
        assert!(workspace_snapshot(&changed, scheme, path).is_err());
    }
    assert!(workspace_snapshot(&daemon, &format!("{scheme}\nstrategy='expert'"), path).is_err());
}
#[test]
fn replacement_is_validated_and_compares_exact_revision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/config.toml");
    let old = config::replace(&path, DAEMON, None, None).unwrap();
    assert!(config::replace(&path, "invalid", None, Some(&old.revision)).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), DAEMON);
    let content = DAEMON.replace("maintenance = false", "maintenance = true");
    let new = config::replace(&path, &content, None, Some(&old.revision)).unwrap();
    assert_ne!(old.revision, new.revision);
    assert!(config::replace(&path, DAEMON, None, Some(&old.revision)).is_err());
    assert_eq!(Snapshot::load(&path).unwrap().revision, new.revision);
}
#[test]
fn game_day_changes_at_four_in_shanghai_including_year_boundary() {
    let before = Utc.with_ymd_and_hms(2025, 12, 31, 19, 59, 59).unwrap();
    let after = Utc.with_ymd_and_hms(2025, 12, 31, 20, 0, 0).unwrap();
    assert_eq!(game_day(before).to_string(), "2025-12-31");
    assert_eq!(game_day(after).to_string(), "2026-01-01");
}
#[test]
fn idempotency_survives_archival_and_conflicts_do_not_execute() {
    let dir = tempfile::tempdir().unwrap();
    let req;
    {
        let mut store = Store::open(dir.path()).unwrap();
        req = request(planner_core::config::revision((MINIMAL).as_bytes()));
        let op = store.admit("op", req.clone(), 100).unwrap();
        assert_eq!(store.admit("different-id", req.clone(), 300).unwrap(), op);
        let mut conflict = req.clone();
        conflict.params = json!({"different":true});
        assert!(store.admit("other", conflict, 100).is_err());
        store.transition("op", Status::Preparing).unwrap();
        store.transition("op", Status::Running).unwrap();
        store
            .finish(
                "op",
                Status::Succeeded,
                Some(json!({"observed":true})),
                None,
            )
            .unwrap();
    }
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(
        store.admit("another", req.clone(), 1000).unwrap().status,
        Status::Succeeded
    );
    assert_eq!(store.find("test-key").unwrap().unwrap().id, "op");
    assert!(store.finish("op", Status::Failed, None, None).is_err());
    assert_eq!(
        req.config_revision,
        planner_core::config::revision(MINIMAL.as_bytes())
    );
}
#[test]
fn unknown_work_is_quarantined_and_not_replayed() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut store = Store::open(dir.path()).unwrap();
        let req = request(planner_core::config::revision((MINIMAL).as_bytes()));
        store.admit("op", req, 100).unwrap();
        store.transition("op", Status::Preparing).unwrap();
    }
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(
        store.get("op").unwrap().unwrap().status,
        Status::RecoveryRequired
    );
    assert!(store.transition("op", Status::Running).is_err());
    assert!(store.get("missing").unwrap().is_none());
    assert!(store.cancel("missing").is_err());
}
#[test]
fn cancellation_is_request_until_running_worker_stops() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let req = request(planner_core::config::revision((MINIMAL).as_bytes()));
    store.admit("op", req, 100).unwrap();
    store.transition("op", Status::Preparing).unwrap();
    store.transition("op", Status::Running).unwrap();
    let op = store.cancel("op").unwrap();
    assert_eq!(op.status, Status::Running);
    assert!(op.cancel_requested);
    assert_eq!(
        store
            .finish("op", Status::Cancelled, None, None)
            .unwrap()
            .status,
        Status::Cancelled
    );
    let mut req = request(planner_core::config::revision((MINIMAL).as_bytes()));
    req.idempotency_key = "second".into();
    store.admit("queued", req, 100).unwrap();
    assert_eq!(store.cancel("queued").unwrap().status, Status::Cancelled);
}
#[test]
fn facts_use_durable_compare_and_swap_and_store_is_exclusive() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut store = Store::open(dir.path()).unwrap();
        assert!(Store::open(dir.path()).is_err());
        assert_eq!(
            store
                .put_fact("pause", "test", None, json!(true))
                .unwrap()
                .version,
            1
        );
        assert!(store.put_fact("pause", "test", None, json!(false)).is_err());
        store
            .put_fact("pause", "test", Some(1), json!(false))
            .unwrap();
    }
    let store = Store::open(dir.path()).unwrap();
    let fact = store.fact("pause", "test").unwrap().unwrap();
    assert_eq!(fact.version, 2);
    assert_eq!(fact.value, json!(false));
}
#[test]
fn admission_does_not_require_config_archive_and_checks_new_deadlines() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let mut req = request(planner_core::config::revision(MINIMAL.as_bytes()));
    store.admit("no-config-archive", req.clone(), 100).unwrap();
    req.idempotency_key = "late-key".into();
    assert!(store.admit("late", req, 201).is_err());
}

#[test]
fn concurrent_replacements_allow_only_one_revision_winner() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let old = config::replace(&path, DAEMON, None, None).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let workers: Vec<_> = (0..2)
        .map(|i| {
            let path = path.clone();
            let rev = old.revision.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                config::replace(&path, &format!("{DAEMON}# writer {i}\n"), None, Some(&rev)).is_ok()
            })
        })
        .collect();
    barrier.wait();
    assert_eq!(
        workers
            .into_iter()
            .filter_map(|w| w.join().ok())
            .filter(|won| *won)
            .count(),
        1
    );
}
#[test]
fn quarantine_keeps_current_ownership_until_explicit_evidence_resolution() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut store = Store::open(dir.path()).unwrap();
        let req = request(planner_core::config::revision((MINIMAL).as_bytes()));
        store.admit("op", req, 100).unwrap();
        store.transition("op", Status::Preparing).unwrap();
    }
    {
        let mut store = Store::open(dir.path()).unwrap();
        assert!(!Status::RecoveryRequired.terminal());
        assert_eq!(store.current().unwrap()[0].status, Status::RecoveryRequired);
        assert!(store.finish("op", Status::Cancelled, None, None).is_err());
        assert!(store.cancel("op").is_err());
        assert!(
            store
                .resolve_recovery("op", Status::Cancelled, None, "")
                .is_err()
        );
    }
    let mut store = Store::open(dir.path()).unwrap();
    assert_eq!(store.current().unwrap().len(), 1);
    store
        .resolve_recovery(
            "op",
            Status::Cancelled,
            None,
            "operator verified worker stopped and examined logs",
        )
        .unwrap();
    assert!(store.current().unwrap().is_empty());
}
#[test]
fn repeated_finish_does_not_append_duplicate_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let req = request(planner_core::config::revision((MINIMAL).as_bytes()));
    store.admit("op", req, 100).unwrap();
    store
        .finish("op", Status::Failed, None, Some("failure".into()))
        .unwrap();
    let events = store.events(0, 100).unwrap().len();
    store
        .finish("op", Status::Failed, None, Some("failure".into()))
        .unwrap();
    assert!(store.is_archived("op").unwrap());
    assert_eq!(store.list(None, 10).unwrap().len(), 1);
    assert_eq!(store.events(0, 100).unwrap().len(), events);
}

#[test]
fn queued_reservation_survives_restart_without_execution_or_quarantine() {
    let dir = tempfile::tempdir().unwrap();
    let original;
    {
        let mut store = Store::open(dir.path()).unwrap();
        let mut req = request(planner_core::config::revision((MINIMAL).as_bytes()));
        req.params = json!({"scheduled_at": 500, "not_before": 500});
        req.latest_start_at = Some(600);
        original = store.admit("reservation", req, 100).unwrap();
    }
    for _ in 0..2 {
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.get("reservation").unwrap().unwrap(), original);
        assert_eq!(store.current().unwrap()[0].status, Status::Queued);
        assert!(!store.is_archived("reservation").unwrap());
    }
}
#[test]
fn interrupted_legacy_batch_uses_normal_recovery() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut store = Store::open(dir.path()).unwrap();
        let mut req = request(planner_core::config::revision((MINIMAL).as_bytes()));
        req.action = "execution.batch".into();
        store.admit("legacy", req, 100).unwrap();
        store.transition("legacy", Status::Preparing).unwrap();
    }
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(
        store.get("legacy").unwrap().unwrap().status,
        Status::RecoveryRequired
    );
}

#[test]
fn recovery_preserves_existing_quarantine_evidence() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut store = Store::open(dir.path()).unwrap();
        let req = request(planner_core::config::revision((MINIMAL).as_bytes()));
        store.admit("op", req, 100).unwrap();
        store.transition("op", Status::Preparing).unwrap();
    }
    let mut quarantined;
    {
        let store = Store::open(dir.path()).unwrap();
        quarantined = store.get("op").unwrap().unwrap();
    }
    quarantined.result = Some(json!({"observed_worker_exit":false}));
    quarantined.error = Some("manual evidence pending".into());
    let db = rusqlite::Connection::open(dir.path().join("state.db")).unwrap();
    db.execute(
        "UPDATE operations SET payload = ?1 WHERE id = 'op'",
        [serde_json::to_string(&quarantined).unwrap()],
    )
    .unwrap();
    drop(db);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.get("op").unwrap().unwrap(), quarantined);
}

#[test]
fn execution_admission_and_recovery_binding_are_atomic_and_terminal_cleanup_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let mut req = request(planner_core::config::revision((MINIMAL).as_bytes()));
    req.action = "execution.run".into();
    store
        .put_fact("execution", "collision", None, json!({"existing":true}))
        .unwrap();
    assert!(
        store
            .reserve_execution("collision", req.clone(), 100, json!({"new":true}))
            .is_err()
    );
    assert!(store.get("collision").unwrap().is_none());
    assert!(store.events(0, 100).unwrap().is_empty());
    let op = store
        .reserve_execution("op", req, 100, json!({"dependencies":[{"root":"snapshots","id":"one"}],"asset_dependencies":[{"cache":"assets","id":"two","budget":100}]}))
        .unwrap();
    assert_eq!(op.status, Status::Preparing);
    assert!(store.fact("execution", "op").unwrap().is_some());
    store.cancel("op").unwrap();
    assert!(store.fact("execution", "op").unwrap().is_some());
    store.finish("op", Status::Cancelled, None, None).unwrap();
    assert!(store.fact("execution", "op").unwrap().is_none());
    assert_eq!(store.events(0, 100).unwrap().len(), 2);
    assert_eq!(store.facts("history.dependency").unwrap().len(), 2);
    assert_eq!(store.facts("history.dependency").unwrap().len(), 2);
    drop(store);
    let store = Store::open(dir.path()).unwrap();
    assert_eq!(store.facts("history.dependency").unwrap().len(), 2);
}

#[test]
fn control_facts_operations_and_clock_commit_or_rollback_together() {
    use planner_core::state::{FactChange, Operation, OperationChange};
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let operation = Operation {
        id: "control".into(),
        request: Request {
            action: "daily.pause".into(),
            profile: Some("fixture".into()),
            idempotency_key: "control".into(),
            config_revision: "revision".into(),
            params: serde_json::json!({"paused":true}),
            latest_start_at: None,
        },
        status: Status::Succeeded,
        cancel_requested: false,
        result: Some(serde_json::json!({"paused":true})),
        error: None,
    };
    let fact = FactChange {
        namespace: "daily.pause".into(),
        key: "fixture".into(),
        expected: None,
        value: Some(serde_json::json!({"paused":true})),
    };
    let mut invalid = operation.clone();
    invalid.request.idempotency_key = "occupied".into();
    invalid.id = "occupied".into();
    store
        .commit_control(
            &[],
            &[OperationChange {
                operation: invalid.clone(),
                expected: None,
                at: 10,
            }],
            &[],
        )
        .unwrap();
    let mut conflict = operation.clone();
    conflict.id = "other".into();
    conflict.request.idempotency_key = "occupied".into();
    // An archived key is also immutable: a fact must not commit if operation admission conflicts.
    assert!(
        store
            .commit_control(
                std::slice::from_ref(&fact),
                &[OperationChange {
                    operation: conflict,
                    expected: None,
                    at: 11
                }],
                &[]
            )
            .is_err()
    );
    assert!(store.fact("daily.pause", "fixture").unwrap().is_none());
    store
        .commit_control(
            &[fact],
            &[OperationChange {
                operation: operation.clone(),
                expected: None,
                at: 12,
            }],
            &[],
        )
        .unwrap();
    assert_eq!(store.operation_view(&operation).unwrap()["created_at"], 12);
    assert_eq!(store.operation_view(&operation).unwrap()["finished_at"], 12);
    assert_eq!(
        store
            .fact("daily.pause", "fixture")
            .unwrap()
            .unwrap()
            .version,
        1
    );
}

#[test]
fn ordinary_fight_freezes_the_configured_medicine_budget_and_native_override() {
    let dir = tempfile::tempdir().unwrap();
    let scheme = "name='test'\n[[schemes]]\nid='run'\ntasks=['fight']\n[schemes.fight]\nmedicine=1\n[schemes.core.Fight]\nmedicine_expire_days=3";
    let snapshot = workspace_snapshot(DAEMON, scheme, &dir.path().join("config.toml")).unwrap();
    let schedule = &snapshot.config.schedules[0];
    assert_eq!(schedule.tasks[1].params["medicine"], json!(1));
    assert_eq!(
        schedule.core.get("Fight", "medicine_expire_days"),
        Some(&json!(3))
    );
    assert!(
        !schedule.tasks[0]
            .params
            .contains_key("medicine_expire_days")
    );
}

#[test]
fn alerts_are_volatile_do_not_consume_replay_sequences_and_follow_commit_outcome() {
    use planner_core::state::FactChange;
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    assert_eq!(store.event("config", json!({})).unwrap().sequence, 1);
    assert_eq!(
        store
            .event("alert", json!({"kind":"once"}))
            .unwrap()
            .sequence,
        0
    );
    store
        .commit_control(
            &[],
            &[],
            &[
                ("alert", json!({"kind":"committed"})),
                ("config", json!({})),
            ],
        )
        .unwrap();
    assert!(
        store
            .commit_control(
                &[FactChange {
                    namespace: "test".into(),
                    key: "missing".into(),
                    expected: Some(1),
                    value: Some(json!({}))
                }],
                &[],
                &[("alert", json!({"kind":"rolled_back"}))]
            )
            .is_err()
    );
    let alerts = store.take_alerts();
    assert_eq!(alerts.len(), 2);
    assert_eq!(alerts[1].data["kind"], "committed");
    assert!(store.take_alerts().is_empty());
    let events = store.events(0, 1000).unwrap();
    assert_eq!(
        events.iter().map(|e| e.sequence).collect::<Vec<_>>(),
        [1, 2]
    );
    store
        .event("alert", json!({"kind":"not_replayed"}))
        .unwrap();
    store
        .put_fact("alert", "legacy", None, json!({"active":true}))
        .unwrap();
    drop(store);
    let store = Store::open(root.path()).unwrap();
    assert!(store.take_alerts().is_empty());
    assert!(store.facts("alert").unwrap().is_empty());
    assert!(
        store
            .events(0, 1000)
            .unwrap()
            .iter()
            .all(|e| e.kind != "alert")
    );
}

fn workspace_snapshot(
    daemon: &str,
    account: &str,
    path: &std::path::Path,
) -> planner_core::Result<Snapshot> {
    let docs = Documents {
        daemon: daemon.into(),
        accounts: [("test".into(), account.into())].into(),
    };
    Snapshot::parse(&docs.encode()?, path)
}
