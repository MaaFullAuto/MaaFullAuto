//! Structured purchase callbacks cross the same ledger/state boundary as live runs.
use planner_core::state::Store;
use planner_execution::{
    BusinessStatus, EvidenceRef, ExecutionStatus,
    evidence::{Reducer, Registration, TaskGoal},
};
use planner_planning::shop::{ShopOutcome, ShopPlan};
use planner_runtime::core::CallbackEvent;

#[test]
fn structured_completion_survives_state_reload_without_touching_historical_state() {
    let plan: ShopPlan = serde_json::from_str(include_str!(
        "../../planner-execution/tests/fixtures/event-shop-sample-plan.json"
    ))
    .unwrap();
    let mut reducer = Reducer::default();
    reducer
        .register(Registration {
            task_id: 16,
            business_id: "task:0".into(),
            core_type: "Custom".into(),
            goal: TaskGoal::Shop {
                plan: Box::new(plan.clone()),
            },
        })
        .unwrap();
    for (index, line) in
        include_str!("../../planner-execution/tests/fixtures/event-shop-result.jsonl")
            .lines()
            .enumerate()
    {
        let event: CallbackEvent = serde_json::from_str(line).unwrap();
        reducer
            .consume(
                &event,
                EvidenceRef {
                    log: "callbacks.jsonl".into(),
                    line: index as u64 + 1,
                    observed_at_ms: event.received_at_ms as u64,
                },
            )
            .unwrap();
    }
    let outcome = reducer.finish("fixture", ExecutionStatus::Finished, None, vec![]);
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Succeeded);
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::open(root.path()).unwrap();
    let now = 1795275012;
    let changes =
        planner_daemon::ledger::changes(&store, "beta", "fixture", &outcome, now).unwrap();
    store.commit_control(&changes, &[], &[]).unwrap();
    drop(store);
    let store = Store::open(root.path()).unwrap();
    let facts = planner_daemon::ledger::preparation_facts(&store, "beta").unwrap();
    let proof = &facts.shop_proofs[&plan.activity_id];
    assert_eq!(proof.fingerprint, plan.fingerprint);
    assert_eq!(proof.outcome(), ShopOutcome::Completed);
    assert!(proof.completion_reference.is_some());
    assert!(proof.insufficient_currency_reference.is_none());
    assert!(
        planner_daemon::ledger::preparation_facts(&store, "alpha")
            .unwrap()
            .shop_proofs
            .is_empty()
    );
}

#[test]
fn stock_shop_capability_failure_is_terminal_without_a_purchase_callback() {
    use planner_daemon::daily::BusinessState;
    use planner_execution::{BusinessResult, ExecutionOutcome};
    use planner_planning::daily::{AdmittedBusiness, BusinessKind, BusinessScope, PreparedState};

    let outcome = ExecutionOutcome {
        attempt_id: "fixture".into(),
        status: ExecutionStatus::Failed,
        businesses: vec![BusinessResult {
            id: "task:0".into(),
            status: BusinessStatus::Failed,
            reason: "core_patch_required:event_shop_result".into(),
            task_ids: vec![],
            evidence: vec![],
            details: serde_json::json!({}),
        }],
        ledger: vec![],
        callback_logs: vec![],
        interrupted_businesses: vec![],
        reason: None,
    };
    let manifest = [AdmittedBusiness {
        id: "task:0".into(),
        kind: BusinessKind::Configured {
            task_index: 0,
            task_type: "Fight".into(),
        },
        scope: BusinessScope::Occurrence,
        state: PreparedState::Ready,
        dependencies: vec![],
    }];
    let report =
        planner_daemon::production::business_report(outcome, &manifest, "frozen-plan").unwrap();
    let business = &report.tasks[0];
    assert_eq!(business.status, BusinessState::Failed);
    assert_eq!(
        business.reason.as_deref(),
        Some("core_patch_required:event_shop_result")
    );
    assert!(!business.retryable);
    assert_eq!(business.evidence, ["frozen-plan"]);
    assert!(!report.recovery_required);
}
