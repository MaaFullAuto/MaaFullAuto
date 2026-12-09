#![cfg(windows)]
use planner_core::state::Store;
use planner_daemon::activity_state::*;
use serde_json::json;
fn window(id: &str, end: i64) -> Lifetime {
    Lifetime {
        activity_id: id.into(),
        starts_at: 100,
        ends_at: end,
    }
}
fn seed(store: &mut Store, profile: &str, id: &str) {
    for ns in [
        "ledger.stage",
        "ledger.reopen",
        "ledger.shop",
        "ledger.reward",
        "ledger.navigation",
        "ledger.roi",
    ] {
        store
            .put_fact(
                ns,
                &format!("{profile}:{id}"),
                None,
                json!({"profile":profile,"activity_id":id}),
            )
            .unwrap();
    }
}
fn remember_all(store: &mut Store, windows: &[Lifetime]) {
    let changes = remember(store, windows, &[]).unwrap();
    store.commit_control(&changes, &[], &[]).unwrap();
}
#[test]
fn expires_all_current_facts_after_shop_deadline_and_preserves_unknown_and_other_activities() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    seed(&mut store, "alpha", "ended");
    seed(&mut store, "beta", "ended");
    seed(&mut store, "alpha", "active");
    seed(&mut store, "alpha", "unknown");
    store
        .put_fact(
            "ledger.credit_fight",
            "alpha",
            None,
            json!({"profile":"alpha","last_completed_game_day":"2026-11-19"}),
        )
        .unwrap();
    store
        .put_fact(
            "daily.intent.history",
            "history",
            None,
            json!({"activity_id":"ended","profile":"alpha"}),
        )
        .unwrap();
    remember_all(&mut store, &[window("ended", 300), window("active", 500)]);
    assert_eq!(collect(&mut store, 299).unwrap(), (0, Some(300)));
    assert_eq!(collect(&mut store, 300).unwrap(), (13, Some(500)));
    assert!(store.fact("ledger.stage", "alpha:ended").unwrap().is_none());
    assert!(store.fact("ledger.stage", "beta:ended").unwrap().is_none());
    assert!(
        store
            .fact("ledger.stage", "alpha:active")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .fact("ledger.stage", "alpha:unknown")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .fact("daily.intent.history", "history")
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .fact("ledger.credit_fight", "alpha")
            .unwrap()
            .is_some()
    );
}
#[test]
fn outstanding_bindings_protect_expired_facts_and_window_extensions_survive_restart() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    seed(&mut store, "alpha", "rerun");
    remember_all(&mut store, &[window("rerun", 300)]);
    store
        .put_fact(
            "execution",
            "attempt",
            None,
            json!({"activity_scope":[{"activity_ids":["rerun"]}]}),
        )
        .unwrap();
    assert_eq!(collect(&mut store, 400).unwrap().0, 0);
    let version = store.fact("execution", "attempt").unwrap().unwrap().version;
    store
        .commit_control(
            &[planner_core::state::FactChange {
                namespace: "execution".into(),
                key: "attempt".into(),
                expected: Some(version),
                value: None,
            }],
            &[],
            &[],
        )
        .unwrap();
    remember_all(&mut store, &[window("rerun", 500)]);
    remember_all(&mut store, &[window("rerun", 250)]);
    drop(store);
    let mut store = Store::open(root.path()).unwrap();
    assert_eq!(collect(&mut store, 499).unwrap(), (0, Some(500)));
    assert_eq!(collect(&mut store, 500).unwrap(), (7, None));
}
#[test]
fn catalog_requires_reward_window_and_inclusive_end_is_converted() {
    let table = json!({"basicInfo":{"a":{"id":"a","hasStage":true,"startTime":100,"endTime":200,"rewardEndTime":300},"b":{"id":"b","hasStage":true,"startTime":100,"endTime":200}}});
    let windows = catalog_windows(&table);
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].ends_at, 301);
}
