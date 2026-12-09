use planner_execution::{evidence::*, *};
use planner_planning::{
    daily::{OrundumIntent, ProductionTarget},
    expert::ShardRecipe,
    rewards::{RewardMarker, RewardOutcome},
    shop::{MissionPageSource, ShopPlan},
};
use planner_runtime::core::{CallbackEvent, CoreCapabilities};
use serde_json::{Value, json};
fn reference(line: u64) -> EvidenceRef {
    EvidenceRef {
        log: "fixture.jsonl".into(),
        line,
        observed_at_ms: 2000000,
    }
}
fn emit(r: &mut Reducer, id: i32, kind: &str, message: i32, mut extra: Value) {
    extra["taskid"] = json!(id);
    extra["taskchain"] = json!(kind);
    r.consume(
        &CallbackEvent {
            message,
            payload: extra,
            received_at_ms: 2000000,
        },
        reference(message as u64),
    )
    .unwrap();
}
fn register(goal: TaskGoal, kind: &str) -> Reducer {
    let mut r = Reducer::default();
    r.register(Registration {
        task_id: 7,
        business_id: "task:0".into(),
        core_type: kind.into(),
        goal,
    })
    .unwrap();
    r
}
fn node(r: &mut Reducer, kind: &str, name: &str) {
    emit(
        r,
        7,
        kind,
        20002,
        json!({"subtask":"ProcessTask","first":["Copilot@WaitUntilEndOfAction"],"details":{"task":name}}),
    );
}
fn finish(r: &Reducer) -> ExecutionOutcome {
    r.finish("attempt", ExecutionStatus::Finished, None, vec![])
}
fn marker() -> RewardMarker {
    RewardMarker {
        activity_id: "event".into(),
        navigation: "Planner@Rewards0".into(),
        available_from: 0,
        available_until: i64::MAX,
        navigation_revision: "fixture".into(),
        page_source: MissionPageSource {
            table: "activity_table.missionData".into(),
            catalog_commit: "a".repeat(40),
            activity_id: "event".into(),
            mission_ids: vec!["m1".into()],
        },
        claim_roi_key: "b".repeat(64),
    }
}
fn entries() -> Vec<CopilotEntry> {
    [false, true]
        .into_iter()
        .enumerate()
        .map(|(index, raid)| CopilotEntry {
            entry_id: index as i64,
            filename: "a.json".into(),
            script_stage_id: "act52side_ex01".into(),
            game_stage_id: if raid {
                "act52side_ex01#f#"
            } else {
                "act52side_ex01"
            }
            .into(),
            code: "YW-EX-1".into(),
            is_raid: raid,
            script_id: 106881,
            activity_id: Some("activity".into()),
            ledger_stage_id: "act52side_ex01".into(),
        })
        .collect()
}
fn load(r: &mut Reducer, index: i64, file: &str) {
    emit(
        r,
        7,
        "Copilot",
        20003,
        json!({"what":"CopilotListLoadTaskFileSuccess","details":{"id":index,"file_name":file,"stage_name":"act52side_ex01"}}),
    );
}
#[test]
fn ordinary_requires_returned_id_matching_type_start_and_completion() {
    let mut r = register(TaskGoal::Ordinary, "Award");
    emit(&mut r, 7, "Other", 10001, json!({}));
    emit(&mut r, 7, "Award", 10002, json!({}));
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
    emit(&mut r, 7, "Award", 10001, json!({}));
    emit(&mut r, 7, "Award", 10002, json!({}));
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Succeeded);
    assert!(finish(&r).ledger.is_empty());
}
#[test]
fn stronghold_badges_require_the_win_target_or_completed_strategies() {
    for (extra, expected) in [
        (None, BusinessStatus::Unknown),
        (
            Some(json!({"what":"StrongholdSettlement","details":{
                "cleared":false,"progress":0,"total":1,"attempted":1
            }})),
            BusinessStatus::Failed,
        ),
        (
            Some(json!({"what":"StrongholdSettlement","details":{
                "cleared":true,"progress":1,"total":1,"attempted":1
            }})),
            BusinessStatus::Succeeded,
        ),
        (
            Some(json!({"what":"StrongholdStrategiesCompleted","details":{"target":3}})),
            BusinessStatus::Succeeded,
        ),
    ] {
        let name = "StrongholdProtocol";
        let mut r = register(TaskGoal::StrongholdBadge { attempts: 1 }, name);
        emit(&mut r, 7, name, 10001, json!({}));
        if let Some(extra) = extra {
            emit(&mut r, 7, name, 20003, extra);
        }
        emit(&mut r, 7, name, 10002, json!({}));
        assert_eq!(finish(&r).businesses[0].status, expected);
    }
}
#[test]
fn global_all_tasks_completed_and_unknown_ids_do_not_prove_any_business() {
    let mut r = register(TaskGoal::Ordinary, "Award");
    emit(&mut r, 999, "Award", 10002, json!({}));
    emit(&mut r, 7, "Award", 3, json!({}));
    assert_eq!(r.unknown_task_callbacks, 1);
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
}
#[test]
fn explicit_task_failure_is_independent_and_generic_subtask_error_is_not_defeat() {
    let mut r = register(TaskGoal::Ordinary, "Award");
    emit(&mut r, 7, "Award", 10000, json!({}));
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Failed);
    let mut r = register(TaskGoal::Copilot { entries: entries() }, "Copilot");
    load(&mut r, 0, "a.json");
    emit(
        &mut r,
        7,
        "Copilot",
        20000,
        json!({"subtask":"ProcessTask"}),
    );
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
    node(&mut r, "Copilot", "FightMissionFailed");
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Failed);
}
#[test]
fn copilot_binds_entry_file_stage_and_mode_before_settlement() {
    let mut r = register(TaskGoal::Copilot { entries: entries() }, "Copilot");
    node(&mut r, "Copilot", "StageDrops-Stars-3");
    load(&mut r, 1, "wrong.json");
    node(&mut r, "Copilot", "StageDrops-Stars-3");
    assert!(finish(&r).ledger.is_empty());
    load(&mut r, 1, "a.json");
    node(&mut r, "Copilot", "StageDrops-Stars-3");
    let result = finish(&r);
    assert!(
        matches!(&result.ledger[0],LedgerEvent::StageCleared{is_raid:true,stage_id,..} if stage_id=="act52side_ex01")
    );
    assert_eq!(result.businesses[0].status, BusinessStatus::Unknown);
}
#[test]
fn reopen_raid_requires_adverse_settlement_even_with_a_matching_script() {
    let entry = entries().pop().unwrap();
    let mut r = register(
        TaskGoal::ReopenCopilot {
            window: (1000, 3000),
            entries: vec![entry],
        },
        "Copilot",
    );
    emit(&mut r, 7, "Copilot", 10001, json!({}));
    load(&mut r, 1, "a.json");
    node(&mut r, "Copilot", "StageDrops-Stars-3");
    assert!(finish(&r).ledger.is_empty());
    node(&mut r, "Copilot", "StageDrops-Stars-Adverse");
    assert!(matches!(
        &finish(&r).ledger[..],
        [
            LedgerEvent::ReopenStageCompleted { is_raid: true, .. },
            LedgerEvent::StageCleared { is_raid: true, .. }
        ]
    ));
}
#[test]
fn copilot_chain_completed_without_stars_is_unknown_and_unrelated_star_is_ignored() {
    let mut r = register(TaskGoal::Copilot { entries: entries() }, "Copilot");
    load(&mut r, 0, "a.json");
    emit(&mut r, 7, "Copilot", 10001, json!({}));
    emit(
        &mut r,
        7,
        "Copilot",
        20002,
        json!({"subtask":"ProcessTask","first":["Other@Begin"],"details":{"task":"StageDrops-Stars-3"}}),
    );
    emit(&mut r, 7, "Copilot", 10002, json!({}));
    assert!(finish(&r).ledger.is_empty());
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
}
#[test]
fn later_error_does_not_erase_valid_battle_fact() {
    let mut r = register(
        TaskGoal::Copilot {
            entries: vec![entries().remove(0)],
        },
        "Copilot",
    );
    load(&mut r, 0, "a.json");
    node(&mut r, "Copilot", "StageDrops-Stars-3");
    emit(&mut r, 7, "Copilot", 10000, json!({}));
    let o = finish(&r);
    assert_eq!(o.ledger.len(), 1);
    assert_eq!(o.businesses[0].status, BusinessStatus::Failed);
}
#[test]
fn reward_receipt_needs_game_page_controls_then_click_not_title_or_chain_only() {
    let mut r = register(TaskGoal::Reward { marker: marker() }, "Custom");
    node(&mut r, "Custom", "Received");
    emit(&mut r, 7, "Custom", 10002, json!({}));
    assert!(finish(&r).ledger.is_empty());
    node(&mut r, "Custom", "MissionReady");
    node(&mut r, "Custom", "Claim");
    node(&mut r, "Custom", "Received");
    assert!(finish(&r).ledger.is_empty());
    node(&mut r, "Custom", "MissionControls");
    node(&mut r, "Custom", "Claim");
    node(&mut r, "Custom", "Received");
    assert!(matches!(
        finish(&r).ledger[0],
        LedgerEvent::RewardObserved {
            outcome: RewardOutcome::Collected,
            ..
        }
    ));
}
#[test]
fn no_claim_is_normal_and_not_all_missions_complete() {
    let mut r = register(TaskGoal::Reward { marker: marker() }, "Custom");
    node(&mut r, "Custom", "MissionReady");
    node(&mut r, "Custom", "NoClaim");
    let o = finish(&r);
    assert_eq!(o.businesses[0].status, BusinessStatus::Skipped);
    assert!(matches!(
        o.ledger[0],
        LedgerEvent::RewardObserved {
            outcome: RewardOutcome::NoClaim,
            ..
        }
    ));
}
fn replay_fixture(text: &str, id: i32, goal: TaskGoal) -> ExecutionOutcome {
    let mut r = Reducer::default();
    r.register(Registration {
        task_id: id,
        business_id: "fixture".into(),
        core_type: "Custom".into(),
        goal,
    })
    .unwrap();
    for (index, line) in text.lines().filter(|s| !s.trim().is_empty()).enumerate() {
        let row: Value = serde_json::from_str(line).unwrap();
        let event = CallbackEvent {
            message: row["message"].as_i64().unwrap() as i32,
            payload: row["payload"].clone(),
            received_at_ms: 2000000,
        };
        r.consume(&event, reference(index as u64 + 1)).unwrap();
    }
    finish(&r)
}
#[test]
fn frozen_upstream_claimed_and_navigation_failure_callbacks_have_distinct_facts() {
    let claimed = replay_fixture(
        include_str!("fixtures/activity-reward-claimed.jsonl"),
        2,
        TaskGoal::Reward { marker: marker() },
    );
    assert_eq!(claimed.businesses[0].status, BusinessStatus::Succeeded);
    assert!(matches!(
        claimed.ledger[0],
        LedgerEvent::RewardObserved {
            outcome: RewardOutcome::Collected,
            ..
        }
    ));
    let failed = replay_fixture(
        include_str!("fixtures/activity-reward-navigation-failed.jsonl"),
        2,
        TaskGoal::Reward { marker: marker() },
    );
    assert!(failed.ledger.is_empty());
    assert_ne!(failed.businesses[0].status, BusinessStatus::Succeeded);
}
fn shop_plan() -> ShopPlan {
    let catalog: planner_planning::catalog::GameCatalog =
        serde_json::from_str(include_str!("fixtures/clearance-catalog.json")).unwrap();
    let a = planner_planning::activity::ActivityData {
        side_stories: vec![planner_planning::activity::SideStory {
            key: "SS".into(),
            name: "测试活动".into(),
            tip: "".into(),
            window: planner_planning::activity::ActivityWindow {
                starts_at: 1000,
                ends_at: 3000,
                timezone_offset: 8,
            },
            stages: vec![],
            minimum_required: None,
        }],
        resource_collection: None,
        mini_games: vec![],
    };
    let mut p = planner_planning::shop::prepare_shops(&catalog, &a, 2000, &Default::default(), &[])
        .unwrap()
        .remove(0);
    p.completed = p.required.iter().cloned().collect();
    p
}
#[test]
fn stock_shop_callbacks_do_not_establish_a_business_outcome() {
    let p = shop_plan();
    let o = replay_fixture(
        include_str!("fixtures/event-shop-insufficient.jsonl"),
        1,
        TaskGoal::Shop { plan: Box::new(p) },
    );
    assert_eq!(o.businesses[0].status, BusinessStatus::Unknown);
    assert!(
        !o.ledger
            .iter()
            .any(|e| matches!(e, LedgerEvent::ShopCompleted { .. }))
    );
}
fn purchase(blacklist: bool) -> Reducer {
    let mut plan = shop_plan();
    if blacklist {
        plan.blacklist = vec!["家具零件".into()];
    }
    let mut reducer = register(
        TaskGoal::Shop {
            plan: Box::new(plan),
        },
        "Custom",
    );
    emit(&mut reducer, 7, "Custom", 10001, json!({}));
    reducer
}

fn shop_receipt(reducer: &mut Reducer, message: i32, reason: &str) {
    emit(
        reducer,
        7,
        "Custom",
        message,
        json!({
            "subtask":"EventShopTask", "what":"EventShopResult",
            "details":{"reason":reason,"purchased_count":2}
        }),
    );
}

#[test]
fn shop_completion_requires_a_structured_receipt_with_or_without_blacklist() {
    for blacklist in [true, false] {
        for (message, reason, status) in [
            (20003, "completed", BusinessStatus::Succeeded),
            (20002, "unlimited_reached", BusinessStatus::Succeeded),
            (20003, "underfunded", BusinessStatus::Skipped),
            (20003, "unknown", BusinessStatus::Unknown),
        ] {
            let mut reducer = purchase(blacklist);
            shop_receipt(&mut reducer, message, reason);
            emit(&mut reducer, 7, "Custom", 10002, json!({}));
            let outcome = finish(&reducer);
            assert_eq!(outcome.businesses[0].status, status);
            assert_eq!(
                outcome.businesses[0].details["event_shop_result"]["purchased_count"],
                2
            );
            assert_eq!(
                outcome.ledger.len(),
                usize::from(status == BusinessStatus::Succeeded)
            );
            if status == BusinessStatus::Skipped {
                assert_eq!(outcome.businesses[0].reason, "insufficient_currency");
            }
        }
    }
}

#[test]
fn shop_failure_overrides_successful_receipt() {
    for message in [20000, 20003, 10000] {
        let mut reducer = purchase(true);
        shop_receipt(&mut reducer, 20002, "completed");
        if message == 20003 {
            shop_receipt(&mut reducer, message, "failed");
        } else {
            emit(
                &mut reducer,
                7,
                "Custom",
                message,
                json!({"subtask":"EventShopTask"}),
            );
        }
        emit(&mut reducer, 7, "Custom", 10002, json!({}));
        let outcome = finish(&reducer);
        assert_eq!(outcome.businesses[0].status, BusinessStatus::Failed);
        assert_eq!(outcome.businesses[0].reason, "event_shop_plugin_failed");
        assert!(outcome.ledger.is_empty());
    }
}

#[test]
fn shop_receipt_requires_bound_completion_inside_window() {
    for (terminal, observed_at_ms, should_record) in [
        (None, 2000000, false),
        (Some(10004), 2000000, false),
        (Some(10002), 4000000, false),
        (Some(10002), 2000000, true),
    ] {
        let mut reducer = purchase(true);
        shop_receipt(&mut reducer, 20003, "completed");
        if let Some(message) = terminal {
            reducer
                .consume(
                    &CallbackEvent {
                        message,
                        payload: json!({"taskid":7,"taskchain":"Custom"}),
                        received_at_ms: observed_at_ms,
                    },
                    EvidenceRef {
                        observed_at_ms: observed_at_ms as u64,
                        ..reference(99)
                    },
                )
                .unwrap();
        }
        emit(&mut reducer, 7, "Custom", 10004, json!({}));
        let outcome = reducer.finish("attempt", ExecutionStatus::Cancelled, None, vec![]);
        assert_eq!(outcome.ledger.len(), usize::from(should_record));
    }
}

fn intent() -> OrundumIntent {
    OrundumIntent {
        recipe: None,
        intent_id: "intent".into(),
        business_id: "task:0".into(),
        targets: vec![
            ProductionTarget {
                facility: "Mfg".into(),
                index: 0,
                product: "shard".into(),
            },
            ProductionTarget {
                facility: "Mfg".into(),
                index: 1,
                product: "gold".into(),
            },
            ProductionTarget {
                facility: "Mfg".into(),
                index: 2,
                product: "gold".into(),
            },
            ProductionTarget {
                facility: "Mfg".into(),
                index: 3,
                product: "record".into(),
            },
            ProductionTarget {
                facility: "Trade".into(),
                index: 0,
                product: "money".into(),
            },
            ProductionTarget {
                facility: "Trade".into(),
                index: 1,
                product: "orundum".into(),
            },
        ],
    }
}
#[test]
fn selected_infrast_file_and_chain_exit_do_not_consume_orundum_intent() {
    let mut r = register(TaskGoal::Production { intent: intent() }, "Infrast");
    emit(&mut r, 7, "Infrast", 10001, json!({}));
    emit(&mut r, 7, "Infrast", 10002, json!({}));
    assert!(finish(&r).ledger.is_empty());
    for (f, i, p) in [
        ("Mfg", 0, "OriginiumShard"),
        ("Mfg", 1, "PureGold"),
        ("Mfg", 2, "PureGold"),
        ("Mfg", 3, "CombatRecord"),
        ("Trade", 0, "Money"),
        ("Trade", 1, "SyntheticJade"),
    ] {
        emit(
            &mut r,
            7,
            "Infrast",
            20003,
            json!({"what":"ProductOfFacility","details":{"facility":f,"index":i,"product":p}}),
        );
    }
    assert!(matches!(
        finish(&r).ledger[0],
        LedgerEvent::ProductionApplied { .. }
    ));
    emit(
        &mut r,
        7,
        "Infrast",
        20003,
        json!({"what":"ProductChangeFail","details":{"facility":"Mfg","index":0}}),
    );
    assert!(matches!(
        finish(&r).ledger[0],
        LedgerEvent::ProductionApplied { .. }
    ));
}
#[test]
fn duplicate_room_targets_cannot_fake_a_six_room_confirmation() {
    let mut i = intent();
    i.targets = vec![i.targets[0].clone(); 6];
    let mut r = Reducer::default();
    assert!(
        r.register(Registration {
            task_id: 7,
            business_id: "task:0".into(),
            core_type: "Infrast".into(),
            goal: TaskGoal::Production { intent: i }
        })
        .is_err()
    );
}
#[test]
fn annihilation_delegation_chain_has_no_quota_success_without_live_evidence() {
    let mut r = register(
        TaskGoal::Annihilation {
            stage: "Annihilation".into(),
        },
        "Custom",
    );
    emit(&mut r, 7, "Custom", 10001, json!({}));
    emit(&mut r, 7, "Custom", 10002, json!({}));
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
    node(&mut r, "Custom", "NoProxy");
    assert_eq!(finish(&r).businesses[0].reason, "no_auto_deploy");
    assert!(finish(&r).ledger.is_empty());
}
#[test]
fn legacy_fight_weekly_quota_requires_correct_chain_and_valid_positive_total() {
    let mut r = register(
        TaskGoal::Annihilation {
            stage: "Annihilation".into(),
        },
        "Fight",
    );
    emit(
        &mut r,
        7,
        "Custom",
        20003,
        json!({"what":"StageDrops","details":{"annihilation_weekly_process":[1800,1800]}}),
    );
    assert!(finish(&r).ledger.is_empty());
    emit(
        &mut r,
        7,
        "Fight",
        20003,
        json!({"what":"StageDrops","details":{"annihilation_weekly_process":[1800,1800]}}),
    );
    assert!(matches!(
        finish(&r).ledger[0],
        LedgerEvent::WeeklyQuota {
            current: 1800,
            total: 1800,
            ..
        }
    ));
}
#[test]
fn crafting_requires_one_output_and_ordered_receipt_return_not_only_core_completed() {
    let mut r = register(
        TaskGoal::Craft {
            operator: "甲".into(),
            item_id: "item".into(),
            quantity: 1,
        },
        "Custom",
    );
    emit(&mut r, 7, "Custom", 10001, json!({}));
    node(&mut r, "Custom", "Workshop");
    node(&mut r, "Custom", "Start");
    node(&mut r, "Custom", "Obtain");
    emit(&mut r, 7, "Custom", 10002, json!({}));
    assert!(finish(&r).ledger.is_empty());
    node(&mut r, "Custom", "Workshop");
    assert!(matches!(
        finish(&r).ledger[0],
        LedgerEvent::Processed { quantity: 1, .. }
    ));
}
#[test]
fn normal_material_shortage_or_low_mood_is_skipped_not_an_alert() {
    let mut r = register(
        TaskGoal::Craft {
            operator: "甲".into(),
            item_id: "item".into(),
            quantity: 1,
        },
        "Custom",
    );
    node(&mut r, "Custom", "LowMood");
    let o = finish(&r);
    assert_eq!(o.businesses[0].status, BusinessStatus::Skipped);
    assert_eq!(o.businesses[0].reason, "low_mood");
    assert!(o.ledger.is_empty());
}
#[test]
fn disconnect_and_cancellation_keep_unknown_active_work_without_synthetic_replay() {
    let mut r = register(TaskGoal::Ordinary, "Fight");
    emit(&mut r, 7, "Fight", 10001, json!({}));
    emit(
        &mut r,
        7,
        "Fight",
        20001,
        json!({"subtask":"ProcessTask","details":{"task":"Prefix@OfflineConfirm"}}),
    );
    assert!(r.disconnected.is_some());
    let o = r.finish("attempt", ExecutionStatus::Cancelled, None, vec![]);
    assert_ne!(o.businesses[0].status, BusinessStatus::Succeeded);
    assert!(o.ledger.is_empty());
}
#[test]
fn partial_callback_tail_retains_durable_evidence_without_truncating_file() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("callbacks.jsonl");
    let line=serde_json::to_vec(&json!({"message":10001,"payload":{"taskid":7,"taskchain":"Award"},"received_at_ms":2000000})).unwrap();
    let mut bytes = line;
    bytes.extend_from_slice(b"\n{interrupted");
    std::fs::write(&p, &bytes).unwrap();
    let mut r = register(TaskGoal::Ordinary, "Award");
    let read = read_log(&p, &mut r).unwrap();
    assert_eq!(read.events, 1);
    assert!(read.partial_tail);
    assert_eq!(std::fs::read(&p).unwrap(), bytes);
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
}

#[test]
fn ordinary_fight_requires_battle_settlement_and_does_not_imply_stage_ledger() {
    let mut r = register(TaskGoal::Fight, "Fight");
    emit(&mut r, 7, "Fight", 10001, json!({}));
    emit(&mut r, 7, "Fight", 10002, json!({}));
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
    node(&mut r, "Other", "StageDrops-Stars-3");
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
    node(&mut r, "Fight", "StageDrops-Stars-3");
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Unknown);
    emit(
        &mut r,
        7,
        "Fight",
        20003,
        json!({
            "subtask":"StageDropsTask","what":"StageDrops","details":{
                "stars":2,"stage":{"stageId":"main_01-07","stageCode":"1-7"},"drops":[]
            }
        }),
    );
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Succeeded);
    assert!(finish(&r).ledger.is_empty());
    emit(
        &mut r,
        7,
        "Fight",
        20003,
        json!({
            "what":"FightStopped","details":{"reason":"defeat","times_finished":1}
        }),
    );
    assert_eq!(finish(&r).businesses[0].status, BusinessStatus::Failed);
    assert_eq!(
        finish(&r).businesses[0].details["fight_stop_reason"],
        "defeat"
    );
}

#[test]
fn private_business_report_binds_attempt_checksum_and_publishes_once() {
    let dir = tempfile::tempdir().unwrap();
    let r = register(TaskGoal::Ordinary, "Award");
    let outcome = finish(&r);
    planner_execution::report::publish_outcome(dir.path(), &outcome).unwrap();
    let restored = planner_execution::report::read_outcome(dir.path(), "attempt").unwrap();
    assert_eq!(restored.attempt_id, "attempt");
    assert!(planner_execution::report::read_outcome(dir.path(), "other").is_err());
    assert!(planner_execution::report::publish_outcome(dir.path(), &outcome).is_err());
    let path = dir.path().join("business-outcome.json");
    let mut value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["outcome"]["reason"] = json!("tampered");
    std::fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(planner_execution::report::read_outcome(dir.path(), "attempt").is_err());
}

#[test]
fn story_requires_panel_and_ordered_start_skip_return_before_ledger() {
    for panel in [false, true] {
        let mut r = register(
            TaskGoal::Story {
                activity_id: "activity".into(),
                stage_id: "story".into(),
                navigation: "Planner@Story".into(),
            },
            "Custom",
        );
        emit(&mut r, 7, "Custom", 10001, json!({}));
        if panel {
            node(&mut r, "Custom", "Planner@Story@PlotPanel");
        }
        for name in [
            "BattleStartPlot",
            "SkipBattlePlotConfirm",
            "EndOfPlot",
            "PlotReturned",
        ] {
            node(&mut r, "Custom", name);
        }
        emit(&mut r, 7, "Custom", 10002, json!({}));
        let outcome = finish(&r);
        assert_eq!(
            outcome.businesses[0].status,
            if panel {
                BusinessStatus::Succeeded
            } else {
                BusinessStatus::Unknown
            }
        );
        assert_eq!(outcome.ledger.len(), usize::from(panel));
    }
}

#[test]
fn login_requires_bound_start_then_home_nodes_and_successful_startup_task() {
    for case in 0..5 {
        let mut reducer = register(TaskGoal::Ordinary, "StartUp");
        emit(&mut reducer, 7, "StartUp", 10001, json!({}));
        if case == 1 {
            node(&mut reducer, "StartUp", "Home");
        }
        emit(
            &mut reducer,
            if case == 2 { 99 } else { 7 },
            "StartUp",
            20001,
            json!({"subtask":if case==3{"Other"}else{"ProcessTask"},"details":{"task":"prefix@GameStart"}}),
        );
        if case != 1 {
            node(&mut reducer, "StartUp", "prefix@Home");
        }
        emit(
            &mut reducer,
            7,
            "StartUp",
            if case == 4 { 10000 } else { 10002 },
            json!({}),
        );
        let events = finish(&reducer).ledger;
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, LedgerEvent::LoginSucceeded { .. }))
                .count(),
            usize::from(case == 0)
        );
    }
    let mut reducer = register(TaskGoal::Ordinary, "StartUp");
    emit(&mut reducer, 7, "StartUp", 10001, json!({}));
    emit(&mut reducer, 7, "StartUp", 10002, json!({}));
    assert!(
        !finish(&reducer)
            .ledger
            .iter()
            .any(|event| matches!(event, LedgerEvent::LoginSucceeded { .. }))
    );
}

#[test]
fn friend_visit_requires_a_completed_daily_limit_marker_in_its_registered_mall() {
    for goal in [TaskGoal::Ordinary, TaskGoal::CreditFight] {
        let mut reducer = register(goal, "Mall");
        emit(&mut reducer, 7, "Mall", 10001, json!({}));
        let visit = json!({"subtask":"ProcessTask", "details":{"task":"VisitLimited"}});
        emit(&mut reducer, 7, "Mall", 20001, visit.clone());
        emit(&mut reducer, 42, "Mall", 20002, visit.clone());
        emit(&mut reducer, 7, "Award", 20002, visit.clone());
        emit(
            &mut reducer,
            7,
            "Mall",
            20002,
            json!({"subtask":"OtherTask","details":{"task":"VisitLimited"}}),
        );
        node(&mut reducer, "Mall", "VisitNext");
        node(&mut reducer, "Mall", "Other@VisitLimited");
        assert!(finish(&reducer).ledger.is_empty());

        emit(&mut reducer, 7, "Mall", 20002, visit);
        emit(&mut reducer, 7, "Mall", 10000, json!({}));
        let result = finish(&reducer);
        assert_eq!(result.businesses[0].status, BusinessStatus::Failed);
        assert!(
            matches!(&result.ledger[..], [LedgerEvent::FriendVisitCompleted { observed_at_ms: 2000000, evidence }] if evidence.len() == 1 && evidence[0].line == 20002)
        );
    }
    for marker in [None, Some("VisitNextBlack")] {
        let mut reducer = register(TaskGoal::Ordinary, "Mall");
        emit(&mut reducer, 7, "Mall", 10001, json!({}));
        if let Some(marker) = marker {
            node(&mut reducer, "Mall", marker);
        }
        emit(&mut reducer, 7, "Mall", 10002, json!({}));
        let result = finish(&reducer);
        assert_eq!(result.businesses[0].status, BusinessStatus::Succeeded);
        assert!(result.ledger.is_empty());
    }
}

#[test]
fn credit_fight_requires_its_registered_mall_battle_settlement() {
    for settlement_chain in ["Fight", "Mall"] {
        let mut reducer = register(TaskGoal::CreditFight, "Mall");
        emit(&mut reducer, 7, "Mall", 10001, json!({}));
        node(&mut reducer, settlement_chain, "StageDrops-Stars-3");
        node(&mut reducer, "Mall", "VisitNextBlack");
        emit(&mut reducer, 7, "Mall", 10002, json!({}));
        let result = finish(&reducer);
        if settlement_chain == "Mall" {
            assert!(matches!(
                &result.ledger[..],
                [LedgerEvent::CreditFightCompleted { .. }]
            ));
        } else {
            assert!(result.ledger.is_empty());
        }
    }
}

#[test]
fn startup_chain_completion_requires_a_confirmed_home_screen() {
    let mut reducer = register(TaskGoal::Ordinary, "StartUp");
    emit(&mut reducer, 7, "StartUp", 10001, json!({}));
    node(&mut reducer, "StartUp", "StartUpBegin");
    emit(&mut reducer, 7, "StartUp", 10002, json!({}));
    assert_eq!(
        finish(&reducer).businesses[0].status,
        BusinessStatus::Failed
    );
    assert_eq!(
        finish(&reducer).businesses[0].reason,
        "startup_home_not_verified"
    );
    node(&mut reducer, "StartUp", "Home");
    assert_eq!(
        finish(&reducer).businesses[0].status,
        BusinessStatus::Succeeded
    );
}

#[test]
fn startup_zero_id_subtasks_bind_only_to_a_unique_active_startup_chain() {
    let mut reducer = register(TaskGoal::Ordinary, "StartUp");
    emit(&mut reducer, 7, "StartUp", 10001, json!({}));
    emit(
        &mut reducer,
        0,
        "StartUp",
        20001,
        json!({"subtask":"ProcessTask","details":{"task":"StartUp@StartToWakeUp"}}),
    );
    emit(
        &mut reducer,
        0,
        "StartUp",
        20002,
        json!({"subtask":"ProcessTask","details":{"task":"StartUp","result":{"template":"SwitchTheme@ToggleSettingsMenu.png"}}}),
    );
    emit(&mut reducer, 7, "StartUp", 10002, json!({}));
    let outcome = finish(&reducer);
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Succeeded);
    assert!(
        outcome
            .ledger
            .iter()
            .any(|event| matches!(event, LedgerEvent::LoginSucceeded { .. }))
    );

    for (started, duplicate, id, chain) in [
        (false, false, 0, "StartUp"),
        (true, true, 0, "StartUp"),
        (true, false, 999, "StartUp"),
        (true, false, 0, "Award"),
    ] {
        let mut reducer = register(TaskGoal::Ordinary, "StartUp");
        if started {
            emit(&mut reducer, 7, "StartUp", 10001, json!({}));
        }
        if duplicate {
            reducer
                .register(Registration {
                    task_id: 8,
                    business_id: "other-startup".into(),
                    core_type: "StartUp".into(),
                    goal: TaskGoal::Ordinary,
                })
                .unwrap();
            emit(&mut reducer, 8, "StartUp", 10001, json!({}));
        }
        emit(
            &mut reducer,
            id,
            chain,
            20002,
            json!({"subtask":"ProcessTask","details":{"task":"Home"}}),
        );
        assert!(reducer.task(7).unwrap().nodes.is_empty());
    }
}

#[test]
fn public_series_drops_prove_farming_without_private_star_nodes() {
    let details = json!({"cur_times":6,"stage":{"stageCode":"TL-4","stageId":"act55side_04"},"stars":3,"drops":[{"itemId":"30012","quantity":12}]});
    for invalid in [
        "valid",
        "single_run",
        "foreign_id",
        "foreign_chain",
        "foreign_subtask",
        "zero_times",
        "no_stars",
        "no_stage",
        "no_drops",
    ] {
        let mut r = register(TaskGoal::Fight, "Fight");
        emit(&mut r, 7, "Fight", 10001, json!({}));
        let mut payload = json!({"subtask":"StageDropsTask","what":"StageDrops","details":details});
        match invalid {
            "single_run" => {
                payload["details"]
                    .as_object_mut()
                    .unwrap()
                    .remove("cur_times");
            }
            "foreign_subtask" => payload["subtask"] = json!("OtherTask"),
            "zero_times" => payload["details"]["cur_times"] = json!(0),
            "no_stars" => payload["details"]["stars"] = Value::Null,
            "no_stage" => payload["details"]["stage"] = Value::Null,
            "no_drops" => payload["details"]["drops"] = Value::Null,
            _ => {}
        }
        emit(
            &mut r,
            if invalid == "foreign_id" { 8 } else { 7 },
            if invalid == "foreign_chain" {
                "Other"
            } else {
                "Fight"
            },
            20003,
            payload,
        );
        emit(&mut r, 7, "Fight", 10002, json!({}));
        let outcome = finish(&r);
        assert_eq!(
            outcome.businesses[0].status,
            if matches!(invalid, "valid" | "single_run") {
                BusinessStatus::Succeeded
            } else {
                BusinessStatus::Unknown
            },
            "{invalid}"
        );
        assert!(outcome.ledger.is_empty());
    }
}

#[test]
fn reopen_single_fight_callback_sample_proves_settlement() {
    let mut reducer = Reducer::default();
    reducer
        .register(Registration {
            task_id: 2,
            business_id: "task:0".into(),
            core_type: "Fight".into(),
            goal: TaskGoal::Fight,
        })
        .unwrap();
    let log = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/reopen-single-fight.jsonl");
    read_log(&log, &mut reducer).unwrap();
    let result = reducer.result_for_task(2).unwrap();
    assert_eq!(result.status, BusinessStatus::Succeeded);
    assert_eq!(result.details["observed_settlements"], 1);
    assert!(result.evidence.iter().any(|r| r.line == 2));
}

#[test]
fn reopen_credits_only_one_matching_native_three_star_receipt() {
    let sample = include_str!("fixtures/reopen-single-fight.jsonl");
    for change in [
        "valid",
        "base_id",
        "wrong_plugin",
        "missing_id",
        "wrong_id",
        "missing_drops",
        "wrong_code",
        "multiple_runs",
        "two_receipts",
        "defeat",
        "stopped_then_complete",
        "error_then_stop",
    ] {
        let mut r = register(
            TaskGoal::ReopenProxy {
                activity_id: "act46sre".into(),
                stage_id: "act46side_04".into(),
                code: "OS-4".into(),
                window: (0, i64::MAX),
            },
            "Fight",
        );
        for row in sample.lines() {
            let event: CallbackEvent = serde_json::from_str(row).unwrap();
            let mut payload = event.payload;
            if event.message == 20003 {
                match change {
                    "base_id" => payload["details"]["stage"]["stageId"] = json!("act46side_04"),
                    "wrong_plugin" => payload["subtask"] = json!("OtherTask"),
                    "missing_id" => payload["details"]["stage"]["stageId"] = Value::Null,
                    "wrong_id" => payload["details"]["stage"]["stageId"] = json!("other_rep"),
                    "missing_drops" => payload["details"]["drops"] = Value::Null,
                    "wrong_code" => payload["details"]["stage"]["stageCode"] = json!("OS-5"),
                    "multiple_runs" => payload["details"]["cur_times"] = json!(2),
                    "two_receipts" => emit(&mut r, 7, "Fight", 20003, payload.clone()),
                    _ => {}
                }
            } else if event.message == 10002 {
                match change {
                    "defeat" => emit(
                        &mut r,
                        7,
                        "Fight",
                        20003,
                        json!({
                            "what":"FightStopped","details":{"reason":"defeat","times_finished":1}
                        }),
                    ),
                    "stopped_then_complete" => emit(&mut r, 7, "Fight", 10004, json!({})),
                    "error_then_stop" => {
                        emit(&mut r, 7, "Fight", 10000, json!({}));
                        emit(&mut r, 7, "Fight", 10004, json!({}));
                    }
                    _ => {}
                }
            }
            emit(&mut r, 7, "Fight", event.message, payload);
        }
        let outcome = finish(&r);
        let expected = match change {
            "valid" | "base_id" => BusinessStatus::Succeeded,
            "defeat" | "error_then_stop" => BusinessStatus::Failed,
            _ => BusinessStatus::Unknown,
        };
        assert_eq!(outcome.businesses[0].status, expected, "{change}");
        if expected == BusinessStatus::Succeeded {
            assert_eq!(outcome.ledger.len(), 2);
            assert!(
                outcome.businesses[0]
                    .evidence
                    .iter()
                    .any(|r| r.line == 20003)
            );
        } else {
            assert!(outcome.ledger.is_empty(), "{change}");
        }
    }
}

#[test]
fn stock_fight_sanity_exits_without_settlements_are_unknown() {
    let cases = [
        ("fight-medicine-limit.jsonl", 4, TaskGoal::Fight),
        ("fight-stone-close-limit.jsonl", 5, TaskGoal::Fight),
        (
            "reopen-stone-limit.jsonl",
            13,
            TaskGoal::ReopenProxy {
                activity_id: "act46sre".into(),
                stage_id: "act46side_03".into(),
                code: "OS-3".into(),
                window: (0, i64::MAX),
            },
        ),
    ];
    for (fixture, task_id, goal) in cases {
        let mut reducer = Reducer::default();
        reducer
            .register(Registration {
                task_id,
                business_id: "task:0".into(),
                core_type: "Fight".into(),
                goal,
            })
            .unwrap();
        let log = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(fixture);
        let replay = read_log(&log, &mut reducer).unwrap();
        assert!(replay.invalid_line.is_none() && !replay.partial_tail);
        let outcome = finish(&reducer);
        assert_eq!(
            outcome.businesses[0].status,
            BusinessStatus::Unknown,
            "{fixture}"
        );
        assert_eq!(outcome.businesses[0].reason, "missing_business_evidence");
        assert!(outcome.ledger.is_empty());
    }
}

#[test]
fn fight_stopped_requires_clean_completion_and_zero_finished_for_sanity_skip() {
    for (reason, times_finished, terminal, expected) in [
        ("insufficient_sanity", 0, 10002, BusinessStatus::Skipped),
        ("insufficient_sanity", 1, 10002, BusinessStatus::Unknown),
        ("insufficient_sanity", 0, 10004, BusinessStatus::Unknown),
        ("insufficient_sanity", 0, 10000, BusinessStatus::Failed),
        ("offline", 0, 10002, BusinessStatus::Failed),
        ("defeat", 0, 10000, BusinessStatus::Failed),
    ] {
        let mut reducer = register(TaskGoal::Fight, "Fight");
        emit(&mut reducer, 7, "Fight", 10001, json!({}));
        emit(
            &mut reducer,
            7,
            "Fight",
            20003,
            json!({
                "what":"FightStopped","details":{"reason":reason,"times_finished":times_finished}
            }),
        );
        emit(&mut reducer, 7, "Fight", terminal, json!({}));
        let result = reducer.result_for_task(7).unwrap();
        assert_eq!(result.status, expected);
        assert_eq!(result.details["fight_stop_reason"], reason);
        assert!(
            result
                .evidence
                .iter()
                .any(|reference| reference.line == 20003)
        );
        assert_eq!(reducer.disconnected.is_some(), reason == "offline");
        assert!(finish(&reducer).ledger.is_empty());
    }
}

#[test]
fn native_annihilation_completed_batch_does_not_require_full_weekly_quota() {
    for progress in [None, Some((740, 1800)), Some((1800, 1800))] {
        let mut reducer = register(
            TaskGoal::Annihilation {
                stage: "Annihilation".into(),
            },
            "Fight",
        );
        emit(&mut reducer, 7, "Fight", 10001, json!({}));
        if let Some((current, total)) = progress {
            emit(
                &mut reducer,
                7,
                "Fight",
                20003,
                json!({"what":"StageDrops","details":{"annihilation_weekly_process":[current,total]}}),
            );
        }
        emit(&mut reducer, 7, "Fight", 10002, json!({}));
        let outcome = finish(&reducer);
        assert_eq!(outcome.businesses[0].status, BusinessStatus::Succeeded);
        assert_eq!(outcome.ledger.len(), usize::from(progress.is_some()));
        if let Some((current, total)) = progress {
            assert_eq!(outcome.businesses[0].details["quota_met"], current == total);
        }
    }
}

#[test]
fn native_annihilation_no_proxy_stays_eligible_for_rescue() {
    let mut reducer = register(
        TaskGoal::Annihilation {
            stage: "Annihilation".into(),
        },
        "Fight",
    );
    emit(&mut reducer, 7, "Fight", 10001, json!({}));
    node(&mut reducer, "Fight", "Fight@Annihilation@UnableToAgent2");
    emit(&mut reducer, 7, "Fight", 10002, json!({}));
    let outcome = finish(&reducer);
    assert_eq!(outcome.businesses[0].reason, "no_auto_deploy");
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Unknown);
    assert_eq!(outcome.businesses[0].details["copilot_required"], true);
}

#[test]
fn manual_recipe_requires_matching_selection_and_confirmation_before_consuming_intent() {
    let mut i = intent();
    i.recipe = Some(ShardRecipe::Device);
    let mut r = register(TaskGoal::Production { intent: i }, "Infrast");
    emit(&mut r, 7, "Infrast", 10001, json!({}));
    for (f, i, p) in [
        ("Mfg", 0, "OriginiumShard"),
        ("Mfg", 1, "PureGold"),
        ("Mfg", 2, "PureGold"),
        ("Mfg", 3, "CombatRecord"),
        ("Trade", 0, "Money"),
        ("Trade", 1, "SyntheticJade"),
    ] {
        emit(
            &mut r,
            7,
            "Infrast",
            20003,
            json!({"what":"ProductOfFacility","details":{"facility":f,"index":i,"product":p}}),
        );
    }
    for recipe in ["Orirock", "Device"] {
        emit(
            &mut r,
            7,
            "Infrast",
            20003,
            json!({
                "what":"OriginiumShardRecipeSelected",
                "details":{"facility":"Mfg","index":0,"recipe":recipe,"already_max":true}
            }),
        );
        assert_eq!(!finish(&r).ledger.is_empty(), recipe == "Device");
    }
    emit(
        &mut r,
        7,
        "Infrast",
        20003,
        json!({
            "what":"OriginiumShardRecipeFailed","details":{"facility":"Mfg","index":0,"recipe":"Device","stage":"verify_product_changed"}
        }),
    );
    emit(&mut r, 7, "Infrast", 10002, json!({}));
    let outcome = finish(&r);
    assert_eq!(
        outcome.businesses[0].reason,
        "explicit_shard_recipe_not_verified"
    );
    assert!(outcome.ledger.is_empty());
}

#[test]
fn legacy_shop_sample_without_structured_receipt_cannot_complete() {
    let plan: ShopPlan =
        serde_json::from_str(include_str!("fixtures/event-shop-sample-plan.json")).unwrap();
    let outcome = replay_fixture(
        include_str!("fixtures/event-shop-sample-completed.jsonl"),
        16,
        TaskGoal::Shop {
            plan: Box::new(plan),
        },
    );
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Unknown);
    assert!(outcome.ledger.is_empty());
}

#[test]
fn patched_core_replay_uses_bound_final_battle_and_native_recipe_receipts() {
    let mut reducer = Reducer::new(CoreCapabilities::from_version("v6.23.3+patches.8"));
    let mut entries = entries();
    entries.truncate(1);
    for (task_id, core_type, goal) in [
        (1, "Fight", TaskGoal::Fight),
        (2, "Copilot", TaskGoal::Copilot { entries }),
        (
            3,
            "Infrast",
            TaskGoal::InfrastRecipe {
                recipe: ShardRecipe::Device,
            },
        ),
        (
            4,
            "Infrast",
            TaskGoal::InfrastRecipe {
                recipe: ShardRecipe::Device,
            },
        ),
    ] {
        reducer
            .register(Registration {
                task_id,
                core_type: core_type.into(),
                business_id: format!("task:{task_id}"),
                goal,
            })
            .unwrap();
    }
    for (index, line) in include_str!("fixtures/patched-core.jsonl")
        .lines()
        .enumerate()
    {
        let event: CallbackEvent = serde_json::from_str(line).unwrap();
        reducer
            .consume(&event, reference(index as u64 + 1))
            .unwrap();
        if event.payload["details"]["will_restart"] == true {
            let early = reducer.result_for_task(2).unwrap();
            assert_eq!(early.status, BusinessStatus::Unknown);
            assert_eq!(
                early.details["entries"][0]["attempts"][0]["outcome"],
                "abandoned_leak"
            );
            assert!(finish(&reducer).ledger.is_empty());
        }
    }
    let fight = reducer.result_for_task(1).unwrap();
    assert_eq!(fight.status, BusinessStatus::Skipped);
    assert_eq!(fight.reason, "insufficient_sanity_without_settlement");
    let copilot = reducer.result_for_task(2).unwrap();
    assert_eq!(copilot.status, BusinessStatus::Succeeded);
    assert_eq!(
        copilot.details["entries"][0]["auto_restart"][2]["state"],
        "Recovered"
    );
    assert_eq!(copilot.details["entries"][0]["attempts"][1]["stars"], 3);
    assert_eq!(
        reducer.result_for_task(3).unwrap().status,
        BusinessStatus::Succeeded
    );
    assert_eq!(
        reducer.result_for_task(4).unwrap().reason,
        "explicit_shard_recipe_not_verified"
    );
    assert!(matches!(
        &finish(&reducer).ledger[..],
        [LedgerEvent::StageCleared { .. }]
    ));
}

#[test]
fn patched_copilot_requires_matching_final_result_and_records_non_perfect_stars() {
    for (outcome, stars, adverse, stage, expected) in [
        (
            "victory",
            1,
            false,
            "act52side_ex01",
            BusinessStatus::Failed,
        ),
        (
            "victory",
            2,
            false,
            "act52side_ex01",
            BusinessStatus::Failed,
        ),
        ("victory", 3, false, "wrong", BusinessStatus::Unknown),
        (
            "victory",
            2,
            true,
            "act52side_ex01",
            BusinessStatus::Succeeded,
        ),
        ("defeat", 0, false, "act52side_ex01", BusinessStatus::Failed),
        (
            "abandoned_leak",
            0,
            false,
            "act52side_ex01",
            BusinessStatus::Failed,
        ),
        (
            "sandbox",
            0,
            false,
            "act52side_ex01",
            BusinessStatus::Unknown,
        ),
    ] {
        let mut reducer = Reducer::new(CoreCapabilities::from_version("v6.23.3+patches.8"));
        reducer
            .register(Registration {
                task_id: 7,
                core_type: "Copilot".into(),
                business_id: "task:0".into(),
                goal: TaskGoal::Copilot {
                    entries: vec![entries().remove(0)],
                },
            })
            .unwrap();
        emit(&mut reducer, 7, "Copilot", 10001, json!({}));
        load(&mut reducer, 0, "a.json");
        node(&mut reducer, "Copilot", "StageDrops-Stars-3");
        assert_eq!(
            finish(&reducer).businesses[0].status,
            BusinessStatus::Unknown
        );
        emit(
            &mut reducer,
            7,
            "Copilot",
            20003,
            json!({
                "what":"CopilotBattleResult","details":{"stage_name":stage,"outcome":outcome,
                    "stars":stars,"is_adverse":adverse,"leaked":false,"attempt":1,"will_restart":false}
            }),
        );
        emit(&mut reducer, 7, "Copilot", 10002, json!({}));
        let result = reducer.result_for_task(7).unwrap();
        assert_eq!(result.status, expected);
        if stage != "wrong" {
            assert_eq!(result.details["entries"][0]["attempts"][0]["stars"], stars);
        }
        assert_eq!(
            finish(&reducer).ledger.len(),
            usize::from(expected == BusinessStatus::Succeeded)
        );
    }
}
