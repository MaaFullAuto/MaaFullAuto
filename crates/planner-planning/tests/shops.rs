mod support;
#[path = "support/tasks.rs"]
mod tasks;
use planner_planning::{
    Inventory, activity::*, catalog::*, clearance::*, copilot::*, daily::*, rewards::*, shop::*,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use tasks::schedule;
fn catalog() -> GameCatalog {
    let mut c: GameCatalog =
        serde_json::from_str(include_str!("fixtures/clearance-catalog.json")).unwrap();
    c.activity_table["missionData"] = json!([{"id":"m1","missionGroup":"event","description":"累计消耗<@color>100</>理智"},{"id":"m2","missionGroup":"other","description":"不相关任务"}]);
    c
}
fn activity() -> ActivityData {
    ActivityData {
        side_stories: vec![SideStory {
            key: "SS".into(),
            name: "测试活动".into(),
            tip: "".into(),
            window: ActivityWindow {
                starts_at: 1000,
                ends_at: 3000,
                timezone_offset: 8,
            },
            stages: vec![
                RecommendedStage {
                    display: "材料".into(),
                    value: "EV-EX-1".into(),
                    drop: "30012".into(),
                },
                RecommendedStage {
                    display: "豁免".into(),
                    value: "EV-EX-2".into(),
                    drop: "30073".into(),
                },
                RecommendedStage {
                    display: "效率".into(),
                    value: "EV-EX-1".into(),
                    drop: "搓玉效率1.0".into(),
                },
            ],
            minimum_required: None,
        }],
        resource_collection: None,
        mini_games: vec![],
    }
}
fn navigation() -> BTreeMap<String, NavigationAssets> {
    let entries = BTreeMap::from([
        (
            "shop".into(),
            vec![NavigationEntry {
                template: "custom-maa-planner/custom-maa-planner-shop.png".into(),
                rect_move: [0, 0, 1, 1],
                size: [1, 1],
            }],
        ),
        (
            "missions".into(),
            vec![NavigationEntry {
                template: "custom-maa-planner/custom-maa-planner-mission.png".into(),
                rect_move: [0, 0, 1, 1],
                size: [1, 1],
            }],
        ),
    ]);
    let images = [
        "custom-maa-planner/custom-maa-planner-shop.png",
        "custom-maa-planner/custom-maa-planner-mission.png",
        "custom-maa-planner/custom-maa-planner-ready.png",
    ]
    .into_iter()
    .map(|name| (name.into(), include_bytes!("fixtures/pixel.png").to_vec()))
    .collect();
    BTreeMap::from([(
        "event".into(),
        NavigationAssets {
            entries,
            shop_ready: vec!["custom-maa-planner/custom-maa-planner-ready.png".into()],
            images,
            source: json!({"kind":"fixture","pack":"v1"}),
        },
    )])
}
fn inv(count: u64) -> Inventory {
    Inventory::observe(&json!({"items":[{"id":"30012","count":count}]})).unwrap()
}

fn completed(c: &GameCatalog) -> BTreeMap<String, BTreeSet<StageKey>> {
    BTreeMap::from([(
        "event".into(),
        activity_scope(c, "event", None)
            .unwrap()
            .required
            .into_iter()
            .collect(),
    )])
}
fn reopen_fixture() -> (GameCatalog, ActivityData) {
    let mut c = catalog();
    c.activity_table["basicInfo"]["event"]["name"] = json!("测试活动·复刻");
    c.activity_table["basicInfo"]["event"]["isReplicate"] = json!(true);
    let stages = &mut c.stage_table["stages"];
    stages["main_01"] = json!({
        "code":"EV-1","zoneId":"zone","difficulty":"NORMAL","hardStagedId":null
    });
    stages["act_02"]["code"] = json!("EV-EX-8");
    stages["act_02#f#"]["code"] = json!("EV-EX-8");
    stages["tutorial"] = json!({
        "code":"EV-TR-1","zoneId":"zone","difficulty":"NORMAL","hardStagedId":null
    });
    stages["story"] = json!({
        "code":"EV-ST-1","zoneId":"zone","difficulty":"NORMAL","isStoryOnly":true,"hardStagedId":null
    });
    let mut a = activity();
    a.side_stories[0].key = "SSReopen".into();
    (c, a)
}

fn recovery_fixture(reopen: bool, close: i64) -> (GameCatalog, ActivityData) {
    let (mut catalog, mut activity) = if reopen {
        reopen_fixture()
    } else {
        (catalog(), activity())
    };
    let opens = close - 10 * 86400;
    activity.side_stories[0].window.starts_at = opens;
    activity.side_stories[0].window.ends_at = close - 1;
    let basic = &mut catalog.activity_table["basicInfo"]["event"];
    basic["startTime"] = json!(opens);
    basic["endTime"] = json!(close - 1);
    catalog.activity_table["zoneToActivity"]["special"] = json!("event");
    catalog.zone_table["zoneValidInfo"]["zone"] = json!({"startTs":opens,"endTs":close-1});
    catalog.zone_table["zoneValidInfo"]["special"] =
        json!({"startTs":close-3*86400,"endTs":close-1});
    catalog.stage_table["stages"]["special_01"] = json!({
        "code":"EV-S-1","zoneId":"special","difficulty":"NORMAL","hardStagedId":null
    });
    (catalog, activity)
}

fn at(value: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(value)
        .unwrap()
        .timestamp()
}

#[test]
fn activity_medicine_uses_stock_and_selected_activity() {
    let close = at("2026-11-20T04:00:00+08:00");
    let now = close - 86400;
    let mut schedule = schedule(
        "[inventory.materials]\nT2=100\n[[tasks]]\ntype='Fight'\nstrategy='expert'\npriority=['chips','purchase_certificates']\nmaterial_stages={}\nfallback_stages=['1-7']\n[tasks.params]\nmedicine=3\n",
    );
    schedule
        .inventory
        .materials
        .insert("30073".into(), planner_core::config::StockTarget::Count(0));
    for (reopen, stock, expected) in [
        (false, None, 3),
        (false, Some(0), i32::MAX),
        (false, Some(100), 0),
        (true, Some(0), i32::MAX),
        (true, Some(100), 0),
    ] {
        let inventory = stock.map(inv);
        let (catalog, activity) = recovery_fixture(reopen, close);
        let shops = prepare_shop_context(
            &catalog,
            &activity,
            now,
            &schedule,
            ShopInputs {
                navigation: &navigation(),
                inventory: inventory.as_ref(),
                ..ShopInputs::default()
            },
        )
        .unwrap();
        let plan = build_daily_plan(
            &schedule,
            now,
            &FrozenSources::default(),
            DailyInputs {
                activity: Some(&activity),
                inventory: Some(&inv(stock.unwrap_or(0))),
                shops: &shops,
                ..Default::default()
            },
        )
        .unwrap();
        let fight = plan
            .tasks
            .iter()
            .find(|task| task.task_type == "Fight")
            .unwrap();
        assert_eq!(fight.params["medicine"], expected);
        assert!(!fight.params.contains_key("drops"));
        assert_eq!(
            plan.shop_medicine
                .get(&fight.business_id)
                .map(String::as_str),
            (expected == 0).then_some("event")
        );
        assert_eq!(
            plan.resource_tasks["Planner@Shop0@Direct"]["next"],
            json!([
                "Planner@Shop0@ShopReady",
                "Planner@Shop0@Entry",
                "Planner@Shop0@DirectMiss"
            ])
        );
        assert_eq!(
            plan.resource_tasks["Planner@Rewards0@ToHome"]["next"],
            json!([
                "Planner@Rewards0@MissionReady",
                "Planner@Rewards0@DirectEntry1",
                "Planner@Rewards0@HomeRoute"
            ])
        );
        assert_eq!(fight.params.get("stone"), None);
        assert!(plan.clearance.is_none());
    }
}

#[test]
fn annihilation_only_schedule_rechecks_account_and_preserves_a_day_before_reset() {
    let schedule =
        schedule("[[tasks]]\ntype='Fight'\nstrategy='expert'\nparams={stage='Annihilation'}\n");
    let now = at("2026-11-21T12:00:00+08:00");
    let reset = at("2026-11-23T04:00:00+08:00");
    let navigation = BTreeMap::new();
    let status = BTreeMap::new();
    let rois = BTreeMap::new();
    let source = CopilotSnapshot::default();
    for (close, garbage, deferred_until) in [
        (reset - 86400, false, Some(reset - 86400)),
        (reset - 86400, true, None),
        (reset - 86400 + 1, false, None),
        (reset - 86400 * 5, false, None),
    ] {
        let (catalog, activity) = recovery_fixture(true, close);
        let completed = BTreeMap::from([(
            "event".into(),
            ss_reopen_scope(&catalog, "event", None)
                .unwrap()
                .required
                .into_iter()
                .collect(),
        )]);
        let mut proofs = BTreeMap::new();
        if garbage {
            let shop = prepare_shops(
                &catalog,
                &activity,
                now,
                &navigation,
                &schedule.sidestory.shop_blacklist,
            )
            .unwrap()
            .remove(0);
            proofs.insert(
                "event".into(),
                ShopProof {
                    observed_at: now - 1,
                    ..proof(&shop)
                },
            );
        }
        let inputs = context(
            &activity,
            Some(&catalog),
            &source,
            &completed,
            &navigation,
            &proofs,
            &status,
            &rois,
        );
        let plan = prepare_daily(&schedule, now, &FrozenSources::default(), inputs).unwrap();
        let decision = plan.annihilation.unwrap();
        assert_eq!(decision.deferred_until, deferred_until, "{close} {garbage}");
        assert_eq!(decision.run, deferred_until.is_none());
        assert_eq!(plan.tasks.is_empty(), deferred_until.is_some());
        assert!(plan.shops.is_empty());
        assert!(
            !plan
                .businesses
                .iter()
                .any(|b| matches!(b.kind, BusinessKind::Reward { .. }))
        );
    }
}

#[test]
fn monday_defers_annihilation_even_when_all_open_activity_has_more_than_three_days_left() {
    let now = at("2026-11-16T12:00:00+08:00");
    let close = at("2026-11-22T04:00:00+08:00");
    let (mut catalog, activity) = recovery_fixture(false, close);
    catalog.zone_table["zoneValidInfo"]["special"]["startTs"] = json!(now);
    let shops = prepare_shops(&catalog, &activity, now, &navigation(), &[]).unwrap();
    let decision = planner_planning::annihilation::decide_annihilation(now, &shops, None);
    assert_eq!(decision.deferred_until, Some(close));
    catalog.zone_table["zoneValidInfo"]["special"]["startTs"] = json!(now + 1);
    let shops = prepare_shops(&catalog, &activity, now, &navigation(), &[]).unwrap();
    assert!(planner_planning::annihilation::decide_annihilation(now, &shops, None).run);
}
fn proof(plan: &ShopPlan) -> ShopProof {
    ShopProof {
        activity_id: plan.activity_id.clone(),
        fingerprint: plan.fingerprint.clone(),
        started: true,
        chain_completed: true,
        completion_reference: Some("completed-purchase".into()),
        insufficient_currency_reference: None,
        observed_at: 1500,
    }
}
#[test]
fn shop_scope_includes_each_raid_and_future_regions_block_early_purchase() {
    let mut c = catalog();
    let n = navigation();
    let p = prepare_shops(&c, &activity(), 2000, &n, &[])
        .unwrap()
        .remove(0);
    let mut done = completed(&c).remove("event").unwrap();
    assert_eq!(shop_eligibility(&p, &done, 2000), ShopEligibility::Ready);
    done.remove(&("act_02".into(), true));
    assert_eq!(
        shop_eligibility(&p, &done, 2000),
        ShopEligibility::StagesIncomplete
    );
    c.activity_table["zoneToActivity"]["future"] = json!("event");
    c.zone_table["zoneValidInfo"]["future"] = json!({"startTs":2500,"endTs":2999});
    let p = prepare_shops(&c, &activity(), 2000, &n, &[])
        .unwrap()
        .remove(0);
    assert_eq!(
        shop_eligibility(&p, &done, 2000),
        ShopEligibility::CatalogIncomplete
    );
}
#[test]
fn scope_fingerprint_invalidates_blacklist_or_targets_but_not_unrelated_commit() {
    let mut c = catalog();
    let p = prepare_shops(&c, &activity(), 2000, &navigation(), &["家具零件".into()])
        .unwrap()
        .remove(0);
    c.commit = "b".repeat(40);
    assert_eq!(
        prepare_shops(&c, &activity(), 2000, &navigation(), &["家具零件".into()]).unwrap()[0]
            .fingerprint,
        p.fingerprint
    );
    assert_ne!(
        prepare_shops(&c, &activity(), 2000, &navigation(), &[]).unwrap()[0].fingerprint,
        p.fingerprint
    );
    let mut stage = c.stage_table["stages"]["act_02"].clone();
    stage["stageId"] = json!("new");
    stage["hardStagedId"] = Value::Null;
    c.stage_table["stages"]["new"] = stage;
    assert_ne!(
        prepare_shops(&c, &activity(), 2000, &navigation(), &["家具零件".into()]).unwrap()[0]
            .fingerprint,
        p.fingerprint
    );
}
#[test]
fn chain_completion_or_insufficient_funds_never_establishes_shop_completion() {
    let p = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[])
        .unwrap()
        .remove(0);
    let mut evidence = proof(&p);
    evidence.completion_reference = None;
    assert_eq!(evidence.outcome(), ShopOutcome::Unknown);
    evidence.insufficient_currency_reference = Some("underfunded".into());
    assert_eq!(evidence.outcome(), ShopOutcome::InsufficientCurrency);
    evidence.insufficient_currency_reference = None;
    evidence.completion_reference = Some("unlimited".into());
    assert_eq!(evidence.outcome(), ShopOutcome::Completed);
    evidence.chain_completed = false;
    assert_eq!(evidence.outcome(), ShopOutcome::Unknown);
}
#[test]
fn garbage_requires_verified_shop_full_clear_and_every_material_goal() {
    let c = catalog();
    let mut s = schedule(
        "[inventory.materials]\nT2=100\n[[tasks]]\ntype='Fight'\nstrategy='expert'\npriority=['chips','purchase_certificates']\nmaterial_stages={}\nfallback_stages=['1-7']\n",
    );
    s.inventory
        .materials
        .insert("30073".into(), planner_core::config::StockTarget::Count(0));
    let n = navigation();
    let d = completed(&c);
    let base = prepare_shops(&c, &activity(), 2000, &n, &s.sidestory.shop_blacklist)
        .unwrap()
        .remove(0);
    let proofs = BTreeMap::from([("event".into(), proof(&base))]);
    let inventory = inv(100);
    let p = prepare_shop_context(
        &c,
        &activity(),
        2000,
        &s,
        ShopInputs {
            navigation: &n,
            completed: &d,
            proofs: &proofs,
            inventory: Some(&inventory),
            ..Default::default()
        },
    )
    .unwrap()
    .remove(0);
    assert!(p.garbage);
    assert_eq!(p.materials[1].target, 0);
    assert!(p.materials[1].exempt);
    let low = inv(99);
    let p = prepare_shop_context(
        &c,
        &activity(),
        2000,
        &s,
        ShopInputs {
            navigation: &n,
            completed: &d,
            proofs: &proofs,
            inventory: Some(&low),
            ..Default::default()
        },
    )
    .unwrap()
    .remove(0);
    assert!(!p.garbage);
    assert!(p.shop_completed);
    let p = prepare_shop_context(
        &c,
        &activity(),
        2000,
        &s,
        ShopInputs {
            navigation: &n,
            completed: &d,
            proofs: &proofs,
            ..Default::default()
        },
    )
    .unwrap()
    .remove(0);
    assert!(!p.materials_complete);
    assert!(!p.garbage);
}
#[test]
fn reopen_shop_uses_reduced_clearance_and_only_verified_empty_store_for_garbage() {
    let (c, activity) = reopen_fixture();
    let schedule = schedule("[[tasks]]\ntype='Fight'\n");
    let nav = navigation();
    let plan = prepare_shops(
        &c,
        &activity,
        2000,
        &nav,
        &schedule.sidestory.shop_blacklist,
    )
    .unwrap()
    .remove(0);
    assert!(plan.catalog_complete);
    assert_eq!(
        plan.required,
        [("act_02".into(), true), ("main_01".into(), false)]
    );
    assert_eq!(plan.blacklist, schedule.sidestory.shop_blacklist);
    let done = BTreeMap::from([("event".into(), plan.required.iter().cloned().collect())]);
    let prepare = |receipt| {
        let evidence = BTreeMap::from([("event".into(), receipt)]);
        prepare_shop_context(
            &c,
            &activity,
            2000,
            &schedule,
            ShopInputs {
                navigation: &nav,
                completed: &done,
                proofs: &evidence,
                ..Default::default()
            },
        )
        .unwrap()
        .remove(0)
    };
    let mut receipt = proof(&plan);
    receipt.completion_reference = None;
    receipt.insufficient_currency_reference = Some("underfunded".into());
    assert!(!prepare(receipt).garbage);
    let emptied = prepare(proof(&plan));
    assert!(emptied.shop_completed && emptied.garbage);
    assert!(!emptied.materials_complete);
    let mut old_navigation = plan;
    old_navigation.navigation_status = NavigationStatus::Disabled;
    assert!(phase(&old_navigation, 0, 0).unwrap().is_some());
}

#[test]
fn reopen_checks_shop_after_each_fight_and_tracks_one_receipt() {
    let (c, activity) = reopen_fixture();
    let schedule = schedule(
        "[session]\nstartup={}\nclosedown={}\n[[tasks]]\ntype='Award'\n[[tasks]]\ntype='Fight'\n[[tasks]]\ntype='Fight'\n",
    );
    let shops = prepare_shops(&c, &activity, 2000, &navigation(), &[]).unwrap();
    let p = build_daily_plan(
        &schedule,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            shops: &shops,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        p.tasks
            .iter()
            .map(|t| t.business_id.as_str())
            .collect::<Vec<_>>(),
        [
            "lifecycle:startup",
            "task:0",
            "task:1",
            "task:2",
            "reward:event",
            "lifecycle:closedown"
        ]
    );
    assert_eq!(
        p.shops.iter().map(|s| s.after_task).collect::<Vec<_>>(),
        [2, 3]
    );
    assert!(
        p.shops
            .iter()
            .all(|phase| phase.after_fight_reward.is_some())
    );

    let retry = build_daily_plan(
        &schedule,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            shops: &shops,
            pending: Some(&BTreeSet::from(["task:2".into()])),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(retry.shops.len(), 1);
    assert!(retry.shops[0].after_fight_reward.is_some());
    assert!(retry.businesses.iter().all(|b| b.id != "reward:event"));
}
#[test]
fn stale_or_future_shop_proof_and_scope_mismatch_are_not_completed() {
    let c = catalog();
    let s = schedule("[[tasks]]\ntype='Award'\n");
    let p = prepare_shops(
        &c,
        &activity(),
        2000,
        &navigation(),
        &s.sidestory.shop_blacklist,
    )
    .unwrap()
    .remove(0);
    for mutate in 0..3 {
        let mut evidence = proof(&p);
        match mutate {
            0 => evidence.fingerprint = "old-scope".into(),
            1 => evidence.observed_at = 2001,
            _ => evidence.observed_at = 999,
        };
        let proofs = BTreeMap::from([("event".into(), evidence)]);
        let plans = prepare_shop_context(
            &c,
            &activity(),
            2000,
            &s,
            ShopInputs {
                proofs: &proofs,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!plans[0].shop_completed);
    }
}
#[test]
fn navigation_assets_freeze_and_validate_templates_relative_clicks_and_crc() {
    let mut n = navigation();
    let plans = prepare_shops(&catalog(), &activity(), 2000, &n, &[]).unwrap();
    n.get_mut("event")
        .unwrap()
        .entries
        .get_mut("shop")
        .unwrap()
        .clear();
    assert_eq!(plans[0].navigation_assets.entries["shop"].len(), 1);
    let mut retired = navigation();
    let assets = retired.get_mut("event").unwrap();
    let bytes = assets
        .images
        .remove("custom-maa-planner/custom-maa-planner-shop.png")
        .unwrap();
    assets.images.insert("Planner@Shop.png".into(), bytes);
    assets.entries.get_mut("shop").unwrap()[0].template = "Planner@Shop.png".into();
    assert!(prepare_shops(&catalog(), &activity(), 2000, &retired, &[]).is_err());
    let mut bad = navigation().remove("event").unwrap();
    bad.entries.get_mut("shop").unwrap()[0].rect_move = [1, 0, 1, 1];
    assert!(bad.validate().is_err());
    let mut bad = navigation().remove("event").unwrap();
    bad.images
        .get_mut("custom-maa-planner/custom-maa-planner-shop.png")
        .unwrap()[20] ^= 1;
    assert!(bad.validate().is_err());
}
#[test]
fn mission_page_anchors_come_from_frozen_game_text_and_roi_identity_changes_with_assets() {
    let c = catalog();
    let p = prepare_shops(&c, &activity(), 2000, &navigation(), &[])
        .unwrap()
        .remove(0);
    assert_eq!(p.mission_texts, ["累计消耗100理智"]);
    assert_eq!(p.mission_page_source.mission_ids, ["m1"]);
    let key = reward_roi_key(&p);
    let mut p = p;
    p.navigation_assets.source["pack"] = json!("v2");
    assert_ne!(key, reward_roi_key(&p));
    assert!(valid_roi([0, 0, 1280, 720]));
    assert!(!valid_roi([1280, 0, 1, 1]));
    assert_eq!(
        roi_from_match("一键领取", [0, 0, 20, 10]),
        Some([0, 0, 28, 18])
    );
    assert!(roi_from_match("任务标题", [0, 0, 20, 10]).is_none());
}
#[test]
fn rewards_do_not_require_shop_or_full_clear_but_do_require_page_text() {
    let mut p = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[])
        .unwrap()
        .remove(0);
    assert!(!p.shop_completed);
    let (task, nodes) = reward_task(&p, 0).unwrap();
    assert_eq!(task.params["task_names"][0], "Planner@Rewards0@ToHome");
    assert_eq!(
        nodes["Planner@Rewards0@MissionReady"]["text"][0],
        "累计消耗100理智"
    );
    assert_eq!(
        nodes["Planner@Rewards0@Open"]["next"],
        json!(["Planner@Rewards0@OpenOcr", "Planner@Rewards0@OpenTemplate"])
    );
    assert_eq!(nodes["Planner@Rewards0@OpenOcr"]["baseTask"], "SS-OpenOcr");
    assert_eq!(
        nodes["Planner@Rewards0@OpenTemplate"]["baseTask"],
        "SS-Open"
    );
    for entrance in ["OpenOcr", "OpenTemplate"] {
        assert_eq!(
            nodes[&format!("Planner@Rewards0@{entrance}")]["next"][0],
            "Planner@Rewards0@Entry"
        );
    }
    let entry = &nodes["Planner@Rewards0@Entry"];
    assert_eq!(
        entry["next"],
        json!(["Planner@Rewards0@MissionReady", "Planner@Rewards0@Entry"])
    );
    assert_eq!(entry["maxTimes"], 2);
    assert_eq!(entry["cache"], false);
    assert!(!nodes.contains_key("Planner@Rewards0@ShopReady"));
    p.mission_texts.clear();
    assert!(reward_task(&p, 0).is_err());
}
#[test]
fn reward_graph_override_is_read_for_each_new_planning_snapshot() {
    use planner_planning::graph_assets::GraphAssets;

    let p = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[])
        .unwrap()
        .remove(0);
    let received = "Planner@Rewards0@Received";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rewards.json");
    let mut overrides: Value =
        serde_json::from_str(include_str!("../graphs/rewards.json")).unwrap();
    overrides["Received"]["specificRect"] = json!([601, 610, 44, 37]);
    overrides["Received"]["postDelay"] = json!(1400);
    std::fs::write(&path, serde_json::to_vec(&overrides).unwrap()).unwrap();
    let first = GraphAssets::load(Some(dir.path())).unwrap();
    let graph = first.with(|| reward_task(&p, 0)).unwrap().1;
    assert_eq!(graph[received]["specificRect"], json!([601, 610, 44, 37]));
    assert_eq!(graph[received]["postDelay"], 1400);
    assert_eq!(
        graph[received]["next"],
        json!([
            "Planner@Rewards0@Received",
            "Planner@Rewards0@ReceiptDismissed"
        ])
    );
    // Unmentioned assets still generate the whole navigation chain.
    assert!(graph.contains_key("Planner@Rewards0@Home"));

    overrides["Received"]["postDelay"] = json!(1750);
    std::fs::write(&path, serde_json::to_vec(&overrides).unwrap()).unwrap();
    let second = GraphAssets::load(Some(dir.path())).unwrap();
    assert_eq!(
        second.with(|| reward_task(&p, 0)).unwrap().1[received]["postDelay"],
        1750
    );
    assert_eq!(
        first.with(|| reward_task(&p, 0)).unwrap().1[received]["postDelay"],
        1400
    );
    assert_eq!(reward_task(&p, 0).unwrap().1[received]["postDelay"], 1200);
}

#[test]
fn cached_roi_has_global_fallback_and_absent_button_is_not_mission_completion() {
    let mut p = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[])
        .unwrap()
        .remove(0);
    p.claim_roi = Some([100, 200, 50, 30]);
    let (t, n) = reward_task(&p, 0).unwrap();
    assert_eq!(
        n["Planner@Rewards0@MissionReady"]["next"][0],
        "Planner@Rewards0@CachedControls"
    );
    assert_eq!(
        n["Planner@Rewards0@CachedControls"]["next"][1],
        "Planner@Rewards0@MissionControls"
    );
    for claim in ["Claim", "CachedClaim"] {
        let next = &n[&format!("Planner@Rewards0@{claim}")]["next"];
        assert_eq!(next[0], "Planner@Rewards0@Received");
        assert_eq!(next[1], "Planner@Rewards0@OperatorSkip");
        assert!(
            !next
                .as_array()
                .unwrap()
                .contains(&json!("Planner@Rewards0@OperatorAdvance"))
        );
    }
    assert_eq!(
        n["Planner@Rewards0@OperatorSkip"]["baseTask"],
        "RecruitingActivitiesRecruitSkip"
    );
    assert_eq!(
        n["Planner@Rewards0@OperatorSkip"]["next"][0],
        "Planner@Rewards0@Received"
    );
    let wait = &n["Planner@Rewards0@WaitAfterReturn"];
    assert_eq!(
        n["Planner@Rewards0@ReturnedToMissions"]["next"],
        wait["next"]
    );
    assert_eq!(
        wait["next"],
        json!([
            "Planner@Rewards0@Received",
            "Planner@Rewards0@WaitAfterReturn"
        ])
    );
    assert_eq!(wait["action"], "DoNothing");
    assert_eq!(wait["exceededNext"], json!(["Planner@Rewards0@NoReceipt"]));
    let received = &n["Planner@Rewards0@Received"];
    assert_eq!(received["baseTask"], "SignInEventEarnRewards");
    assert_eq!(received["action"], "ClickRect");
    assert_eq!(received["specificRect"], json!([620, 625, 40, 35]));
    assert_eq!(received["postDelay"], 1200);
    assert_eq!(received["maxTimes"], 10);
    assert_eq!(
        received["next"],
        json!([
            "Planner@Rewards0@Received",
            "Planner@Rewards0@ReceiptDismissed"
        ])
    );
    assert_eq!(
        n["Planner@Rewards0@ReceiptDismissed"],
        json!({"algorithm": "JustReturn", "action": "DoNothing", "next": []})
    );
    let ev = |name: &str| RewardNodeEvidence {
        node: format!("Planner@Rewards0@{name}"),
        reference: "ref".into(),
    };
    let mut animation = vec![
        ev("MissionReady"),
        ev("CachedClaim"),
        ev("OperatorSkip"),
        ev("OperatorAdvance"),
    ];
    assert_eq!(
        reduce_reward_evidence(&t.marker, &animation, 2000).unwrap(),
        RewardOutcome::Unknown
    );
    animation.push(ev("Received"));
    animation.push(ev("Received"));
    animation.push(ev("ReceiptDismissed"));
    assert_eq!(
        reduce_reward_evidence(&t.marker, &animation, 2000).unwrap(),
        RewardOutcome::Collected
    );
    assert_eq!(
        reduce_reward_evidence(&t.marker, &[ev("Received")], 2000).unwrap(),
        RewardOutcome::Unknown
    );
    assert_eq!(
        reduce_reward_evidence(&t.marker, &[ev("MissionReady"), ev("NoClaim")], 2000).unwrap(),
        RewardOutcome::NoClaim
    );
    assert_eq!(
        reduce_reward_evidence(
            &t.marker,
            &[ev("MissionReady"), ev("Claim"), ev("Received")],
            2000
        )
        .unwrap(),
        RewardOutcome::Collected
    );
    assert_eq!(
        reduce_reward_evidence(
            &t.marker,
            &[ev("MissionReady"), ev("Claim"), ev("Received")],
            3000
        )
        .unwrap(),
        RewardOutcome::Unknown
    );
}
#[test]
fn daily_dynamic_phase_indices_move_with_reward_and_startup_insertion() {
    let c = catalog();
    let s = schedule(
        "[session]\nstartup={}\nclosedown={}\n[[tasks]]\ntype='Award'\n[[tasks]]\ntype='Clearance'\n[[tasks]]\ntype='Fight'\nparams={stage='1-7'}\n[[tasks]]\ntype='Infrast'\n[tasks.processing]\nstrategy={'甲'=['T4']}\n",
    );
    let n = navigation();
    let mut shops = prepare_shops(&c, &activity(), 2000, &n, &s.sidestory.shop_blacklist).unwrap();
    shops[0].completed = completed(&c).remove("event").unwrap();
    let scripts: Vec<Script> =
        serde_json::from_str(include_str!("fixtures/clearance-scripts.json")).unwrap();
    let clearance = prepare_clearance(&scripts, &c, &activity(), 2000, None).unwrap();
    let inventory = inv(0);
    let pc = json!({"item_table":{"items":{"purple":{"name":"紫料","rarity":"TIER_4","itemType":"MATERIAL"}}},"building_data":{"workshopFormulas":{"p":{"formulaId":"p","formulaType":"F_EVOLVE","itemId":"purple","costs":[{"id":"raw","count":2}],"goldCost":100,"count":1}}}});
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            shops: &shops,
            clearance: Some(&clearance),
            processing: Some(ProcessingContext {
                catalog: &pc,
                catalog_commit: &c.commit,
                inventory: &inventory,
                roster: None,
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        p.tasks
            .iter()
            .map(|t| t.business_id.as_str())
            .collect::<Vec<_>>(),
        [
            "lifecycle:startup",
            "task:0",
            "task:1",
            "task:2",
            "reward:event",
            "task:3",
            "lifecycle:closedown"
        ]
    );
    assert_eq!(p.clearance.unwrap().before_task, Some(2));
    assert_eq!(p.shops[0].after_task, 3);
    assert_eq!(p.processing[0].before_task, 5);
    assert_eq!(p.resource_images.len(), 3);
    assert!(p.attachments.contains_key("clearance-1.json"));
}
#[test]
fn reward_only_retry_runs_even_when_farming_is_skipped_and_disabled_navigation_is_shop_only() {
    let s = schedule(
        "[session]\nstartup={}\n[[tasks]]\ntype='Fight'\nparams={stage='1-7'}\n[[tasks]]\ntype='Award'\n",
    );
    let mut shops = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[]).unwrap();
    shops[0].navigation_status = NavigationStatus::Disabled;
    let pending = BTreeSet::from(["reward:event".into()]);
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            shops: &shops,
            pending: Some(&pending),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.tasks.len(), 2);
    assert_eq!(p.tasks[0].task_type, "StartUp");
    assert_eq!(p.tasks[1].business_id, "reward:event");
    assert!(p.shops.is_empty());
}
#[test]
fn award_without_fight_ignores_even_invalid_activity_reward_assets() {
    let s = schedule("[[tasks]]\ntype='Award'\n");
    let mut shops = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[]).unwrap();
    shops[0].mission_texts.clear();
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            shops: &shops,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.tasks.len(), 1);
    assert_eq!(p.tasks[0].task_type, "Award");
    assert!(p.failures.is_empty());
    assert!(p.shop_contexts.is_empty());
    assert!(p.resource_images.is_empty());
    assert_eq!(p.businesses.len(), 1);
}
#[test]
fn sidestory_receipt_stays_at_its_fight_position_when_retrying_other_tasks() {
    let s = schedule(
        "[[tasks]]\ntype='Infrast'\n[[tasks]]\ntype='Fight'\n[[tasks]]\ntype='Mall'\n[[tasks]]\ntype='Award'\n",
    );
    let shops = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[]).unwrap();
    let pending = BTreeSet::from(["task:0".into(), "reward:event".into(), "task:2".into()]);
    for selection in [None, Some(&pending)] {
        let p = build_daily_plan(
            &s,
            2000,
            &FrozenSources::default(),
            DailyInputs {
                shops: &shops,
                pending: selection,
                ..Default::default()
            },
        )
        .unwrap();
        let ids: Vec<_> = p
            .tasks
            .iter()
            .map(|t| t.business_id.as_str())
            .filter(|id| !id.starts_with("lifecycle:"))
            .collect();
        assert!(p.businesses.iter().any(|b| matches!(
            b.kind,
            BusinessKind::Reward {
                fight_task_index: Some(1),
                ..
            }
        )));
        if selection.is_some() {
            assert_eq!(ids, ["task:0", "reward:event", "task:2"]);
        } else {
            assert_eq!(
                ids,
                ["task:0", "task:1", "reward:event", "task:2", "task:3"]
            );
        }
    }
}
#[test]
fn annihilation_and_disabled_fight_do_not_admit_sidestory() {
    let s = schedule(
        "[[tasks]]\ntype='Fight'\nparams={stage='Annihilation'}\n[[tasks]]\ntype='Fight'\nenabled=false\n",
    );
    let shops = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[]).unwrap();
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            shops: &shops,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(p.shops.is_empty() && p.shop_contexts.is_empty());
    assert!(
        !p.businesses
            .iter()
            .any(|b| matches!(b.kind, BusinessKind::Reward { .. }))
    );
}
#[allow(clippy::too_many_arguments)]
fn context<'a>(
    a: &'a ActivityData,
    c: Option<&'a GameCatalog>,
    source: &'a CopilotSnapshot,
    empty: &'a BTreeMap<String, BTreeSet<StageKey>>,
    n: &'a BTreeMap<String, NavigationAssets>,
    proofs: &'a BTreeMap<String, ShopProof>,
    status: &'a BTreeMap<String, NavigationStatus>,
    rois: &'a BTreeMap<String, [u32; 4]>,
) -> FullDailyContext<'a> {
    FullDailyContext {
        previous_businesses: None,
        frozen_activity_scope: None,
        weekly_override: None,
        account: None,
        activity: a,
        catalog: c,
        processing_catalog: None,
        campaign_table: None,
        copilot: source,
        completed: empty,
        normal_observations: &[],
        navigation: n,
        shop_proofs: proofs,
        navigation_status: status,
        claim_rois: rois,
        pending: None,
        manual_entry: None,
        sss_auto: None,
    }
}
#[test]
fn full_daily_missing_account_or_catalog_is_not_zero_inventory_and_keeps_independent_award() {
    let s = schedule(
        "[inventory.materials]\nT2=100\n[[tasks]]\ntype='Fight'\nstrategy='expert'\npriority=['chips','purchase_certificates']\nmaterial_stages={}\nfallback_stages=['1-7']\n[[tasks]]\ntype='Award'\n",
    );
    let a = activity();
    let source = CopilotSnapshot::default();
    let p = prepare_daily(
        &s,
        2000,
        &FrozenSources::default(),
        context(
            &a,
            None,
            &source,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
            &BTreeMap::new(),
        ),
    )
    .unwrap();
    assert_eq!(p.tasks.len(), 1);
    assert_eq!(p.tasks[0].task_type, "Award");
    assert!(p.failures.iter().any(|f| f.id == "task:0"));
    assert!(!p.diagnostics.iter().any(|f| f.kind == "clearance"));
    assert!(p.diagnostics.iter().any(|f| f.kind == "shops"));
}
#[test]
fn full_daily_derives_garbage_and_uses_chip_calendar_after_completed_activity() {
    let c = catalog();
    let mut s = schedule(
        "[inventory]\nchips={3261=20}\n[inventory.materials]\nT2=100\n[[tasks]]\ntype='Fight'\nstrategy='expert'\npriority=['chips','purchase_certificates']\nmaterial_stages={}\nfallback_stages=['1-7']\n[[tasks]]\ntype='Award'\n",
    );
    s.inventory
        .materials
        .insert("30073".into(), planner_core::config::StockTarget::Count(0));
    let a = activity();
    let source = CopilotSnapshot::default();
    let n = navigation();
    let d = completed(&c);
    let base = prepare_shops(&c, &a, 2000, &n, &s.sidestory.shop_blacklist)
        .unwrap()
        .remove(0);
    let proofs = BTreeMap::from([("event".into(), proof(&base))]);
    let cultivate = json!({"items":[{"id":"30012","count":99}],"characters":[]});
    let player = json!({"charInfoMap":{}});
    let st = BTreeMap::new();
    let rois = BTreeMap::new();
    let mut ctx = context(&a, Some(&c), &source, &d, &n, &proofs, &st, &rois);
    ctx.account = Some(PlayerSnapshot {
        cultivate: &cultivate,
        player_info: &player,
    });
    let mut p = prepare_daily(&s, 2000, &FrozenSources::default(), ctx).unwrap();
    assert!(p.shop_contexts[0].shop_completed);
    assert!(!p.shop_contexts[0].garbage);
    assert_eq!(p.shops.len(), 1);
    let fight = p.tasks.iter().find(|t| t.task_type == "Fight").unwrap();
    assert_eq!(fight.params["stage"], "EV-EX-1");
    assert_eq!(
        p.farming[0].drop_goal(&p.shop_contexts, 2000),
        Some(("30012", 1))
    );
    let mut continuation = p.farming_continuations.remove(&fight.business_id).unwrap();
    let next = continuation
        .after_drops(
            BTreeMap::from([("30012".into(), 1)]),
            &p.shop_contexts,
            2000,
            None,
        )
        .unwrap()
        .unwrap();
    assert_eq!(next.stage, "PR-A-1");
    assert_eq!(next.drop_goal(&p.shop_contexts, 2000), Some(("3261", 20)));
    assert_eq!(continuation.garbage_activities(), ["SS"]);
    assert!(p.tasks.iter().any(|t| t.business_id == "reward:event"));
    assert!(p.failures.is_empty());
}
#[test]
fn shop_event_reducer_keeps_underfunded_and_requires_a_started_clean_attempt() {
    let events = vec![
        ShopEvent::Started,
        ShopEvent::Underfunded {
            reference: "funds".into(),
        },
        ShopEvent::PurchaseCompleted {
            reference: "unlimited".into(),
        },
        ShopEvent::ChainCompleted,
    ];
    assert_eq!(
        reduce_shop_events("event", "scope", &events, 2000).outcome(),
        ShopOutcome::InsufficientCurrency
    );
    let mut error = events;
    error.push(ShopEvent::ChainError);
    assert_eq!(
        reduce_shop_events("event", "scope", &error, 2000).outcome(),
        ShopOutcome::Unknown
    );
    assert_eq!(
        reduce_shop_events(
            "event",
            "scope",
            &[
                ShopEvent::PurchaseCompleted {
                    reference: "unlimited".into()
                },
                ShopEvent::ChainCompleted
            ],
            2000
        )
        .outcome(),
        ShopOutcome::Unknown
    );
}
#[test]
fn full_daily_completed_weekly_quota_skips_rescue_preparation_and_game_task() {
    let s = schedule(
        "[[tasks]]\ntype='Fight'\nstrategy='expert'\nparams={stage='Annihilation',times=2}\n",
    );
    let a = ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    let source = CopilotSnapshot::default();
    let d = BTreeMap::new();
    let n = BTreeMap::new();
    let proofs = BTreeMap::new();
    let status = BTreeMap::new();
    let rois = BTreeMap::new();
    let cultivate = json!({"items":[],"characters":[]});
    let player = json!({"status":{"storeTs":1500},"campaign":{"reward":{"current":1800,"total":1800}},"charInfoMap":{}});
    let mut ctx = context(&a, None, &source, &d, &n, &proofs, &status, &rois);
    ctx.account = Some(PlayerSnapshot {
        cultivate: &cultivate,
        player_info: &player,
    });
    let p = prepare_daily(&s, 2000, &FrozenSources::default(), ctx).unwrap();
    assert!(p.tasks.is_empty());
    assert!(p.annihilation.unwrap().completed);
    assert!(p.failures.is_empty());
    assert!(p.annihilation_rescue.is_none());
}
#[test]
fn full_daily_processing_preparation_failure_keeps_base_and_award() {
    let s = schedule(
        "[[tasks]]\ntype='Infrast'\nprocessing={strategy={'甲'=['T4']}}\n[[tasks]]\ntype='Award'\n",
    );
    let a = ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    let source = CopilotSnapshot::default();
    let d = BTreeMap::new();
    let n = BTreeMap::new();
    let proofs = BTreeMap::new();
    let status = BTreeMap::new();
    let rois = BTreeMap::new();
    let cultivate = json!({"items":[]});
    let player = json!({});
    let mut ctx = context(&a, None, &source, &d, &n, &proofs, &status, &rois);
    ctx.account = Some(PlayerSnapshot {
        cultivate: &cultivate,
        player_info: &player,
    });
    let p = prepare_daily(&s, 2000, &FrozenSources::default(), ctx).unwrap();
    assert_eq!(
        p.tasks
            .iter()
            .map(|t| t.task_type.as_str())
            .collect::<Vec<_>>(),
        ["Infrast", "Award"]
    );
    assert_eq!(p.failures[0].id, "task:0");
    assert!(p.processing.is_empty());
}
#[test]
fn explicit_clearance_skips_without_open_objectives_even_without_a_roster() {
    let s = schedule("[[tasks]]\ntype='Clearance'\n");
    let catalog = catalog();
    let active = activity();
    let closed = ActivityData {
        side_stories: vec![],
        ..active.clone()
    };
    let completed = completed(&catalog);
    let source = CopilotSnapshot::default();
    for (activity, reason) in [(&active, "已完成"), (&closed, "没有开放")] {
        let plan = prepare_daily(
            &s,
            2000,
            &FrozenSources::default(),
            context(
                activity,
                Some(&catalog),
                &source,
                &completed,
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
                &BTreeMap::new(),
            ),
        )
        .unwrap();
        assert!(plan.tasks.is_empty());
        assert!(plan.failures.is_empty());
        assert!(plan.clearance.is_none());
        assert!(
            matches!(&plan.businesses[0].state, PreparedState::Skipped { reason: detail } if detail.contains(reason))
        );
    }
}

#[test]
fn explicit_clearance_preparation_failure_keeps_fight_and_rewards() {
    let c = catalog();
    let s = schedule(
        "[[tasks]]\ntype='Clearance'\n[[tasks]]\ntype='Fight'\nparams={stage='1-7'}\n[[tasks]]\ntype='Award'\n",
    );
    let a = activity();
    let source = CopilotSnapshot::default();
    let n = navigation();
    let d = BTreeMap::new();
    let proofs = BTreeMap::new();
    let status = BTreeMap::new();
    let rois = BTreeMap::new();
    let p = prepare_daily(
        &s,
        2000,
        &FrozenSources::default(),
        context(&a, Some(&c), &source, &d, &n, &proofs, &status, &rois),
    )
    .unwrap();
    assert_eq!(
        p.tasks
            .iter()
            .map(|t| t.business_id.as_str())
            .collect::<Vec<_>>(),
        ["task:1", "reward:event", "task:2"]
    );
    assert!(p.failures.iter().any(|f| f.id == "task:0"));
    assert!(p.diagnostics.iter().any(|f| f.kind == "clearance"));
}

#[test]
fn fight_uses_verified_material_stages_before_stock_farming_without_jobs_or_roster() {
    let mut catalog = catalog();
    catalog.stage_table["stages"]["main"] = json!({
        "stageId":"main","levelId":"activities/act/level_main","code":"EV-1",
        "zoneId":"zone","difficulty":"NORMAL","hardStagedId":null,"unlockCondition":[]
    });
    catalog.stage_table["stages"]["main_2"] = json!({
        "stageId":"main_2","levelId":"activities/act/level_main_2","code":"EV-2",
        "zoneId":"zone","difficulty":"NORMAL","hardStagedId":null,"unlockCondition":[]
    });
    let mut activity = activity();
    activity.side_stories[0].stages.push(RecommendedStage {
        value: "EV-1".into(),
        display: "普通材料关".into(),
        drop: "30012".into(),
    });
    activity.side_stories[0].stages.push(RecommendedStage {
        value: "EV-2".into(),
        display: "另一个普通材料关".into(),
        drop: "30011".into(),
    });
    let schedule = schedule(
        "[inventory]\nchips={3261=1}\npurchase_certificates=1\n[inventory.materials]\nT1=100\nT2=100\n[[tasks]]\ntype='Fight'\nstrategy='expert'\npriority=['chips','purchase_certificates']\nmaterial_stages={}\nfallback_stages=['1-7']\n",
    );
    let source = CopilotSnapshot::default();
    let cultivate = json!({"items":[{"id":"30012","count":10000}]});
    let player = json!({});
    let navigation = navigation();
    let proofs = BTreeMap::new();
    let statuses = BTreeMap::new();
    let rois = BTreeMap::new();
    for normal_cleared in [false, true] {
        let mut cleared = BTreeMap::new();
        if normal_cleared {
            cleared.insert("event".into(), BTreeSet::from([("main".into(), false)]));
        }
        let mut inputs = context(
            &activity,
            Some(&catalog),
            &source,
            &cleared,
            &navigation,
            &proofs,
            &statuses,
            &rois,
        );
        inputs.account = Some(PlayerSnapshot {
            cultivate: &cultivate,
            player_info: &player,
        });
        let plan = prepare_daily(&schedule, 2000, &FrozenSources::default(), inputs).unwrap();
        assert!(plan.clearance.is_none());
        assert!(
            !plan
                .diagnostics
                .iter()
                .any(|issue| issue.kind.starts_with("copilot"))
        );
        assert_eq!(
            plan.farming[0].stage,
            if normal_cleared { "EV-1" } else { "PR-A-1" }
        );
        assert!(
            plan.tasks
                .iter()
                .any(|task| task.business_id == "reward:event")
        );
        let mut continuation = plan.farming_continuations["task:0"].clone();
        let cleared_in_this_run = BTreeSet::from([("main".into(), false)]);
        assert_eq!(
            continuation
                .select(2000, Some(&cleared_in_this_run))
                .unwrap()
                .stage,
            "EV-1"
        );
        let both_cleared = BTreeSet::from([("main".into(), false), ("main_2".into(), false)]);
        assert_eq!(
            continuation
                .select(2000, Some(&both_cleared))
                .unwrap()
                .stage,
            "EV-2"
        );
        if !normal_cleared {
            let next = continuation
                .after_drops(
                    BTreeMap::from([("3261".into(), 1)]),
                    &plan.shop_contexts,
                    2000,
                    None,
                )
                .unwrap()
                .unwrap();
            assert_eq!(next.stage, "AP-5");
            let last = continuation
                .after_drops(
                    BTreeMap::from([("4006".into(), 1)]),
                    &plan.shop_contexts,
                    2000,
                    None,
                )
                .unwrap()
                .unwrap();
            assert_eq!(last.stage, "1-7");
        }
    }
}
#[test]
fn missing_navigation_is_a_blocked_shop_phase_and_explicit_reward_failure() {
    let s = schedule("[[tasks]]\ntype='Fight'\nparams={stage='1-7'}\n[[tasks]]\ntype='Award'\n");
    let shops = prepare_shops(&catalog(), &activity(), 2000, &BTreeMap::new(), &[]).unwrap();
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            shops: &shops,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.shops[0].blocked_reason.as_deref(), Some("entry_missing"));
    assert!(p.shops[0].requires_live_eligibility);
    assert!(
        p.failures
            .iter()
            .any(|f| f.id == "reward:event" && f.reason == "mission_entry_missing")
    );
}
#[test]
fn workshop_snapshot_from_another_commit_is_not_mixed_into_daily() {
    let s = schedule("[[tasks]]\ntype='Infrast'\nprocessing={strategy={'甲'=['T4']}}\n");
    let c = catalog();
    let a = ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    let source = CopilotSnapshot::default();
    let d = BTreeMap::new();
    let n = BTreeMap::new();
    let proofs = BTreeMap::new();
    let status = BTreeMap::new();
    let rois = BTreeMap::new();
    let cultivate = json!({"items":[]});
    let player = json!({});
    let pc = json!({"commit":"b".repeat(40)});
    let mut ctx = context(&a, Some(&c), &source, &d, &n, &proofs, &status, &rois);
    ctx.account = Some(PlayerSnapshot {
        cultivate: &cultivate,
        player_info: &player,
    });
    ctx.processing_catalog = Some(&pc);
    let p = prepare_daily(&s, 2000, &FrozenSources::default(), ctx).unwrap();
    assert!(p.processing.is_empty());
    assert!(p.failures[0].reason.contains("same frozen commit"));
}
#[test]
fn reward_marker_cannot_be_reused_with_another_task_entry() {
    let p = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[])
        .unwrap()
        .remove(0);
    let (mut task, _) = reward_task(&p, 0).unwrap();
    task.validate().unwrap();
    task.params["task_names"] = json!(["Planner@Other@ToHome"]);
    assert!(task.validate().is_err());
}
#[test]
fn typed_activity_query_preserves_three_kinds_and_snapshot_freshness() {
    let mut a = activity();
    a.resource_collection = Some(ResourceCollection {
        window: ActivityWindow {
            starts_at: 1000,
            ends_at: 3000,
            timezone_offset: 8,
        },
        tip: "all open".into(),
        is_resource_collection: true,
    });
    a.mini_games = vec![MiniGame {
        window: ActivityWindow {
            starts_at: 2500,
            ends_at: 4000,
            timezone_offset: 8,
        },
        display: "小游戏".into(),
        value: "game".into(),
        tip: None,
        minimum_required: None,
        display_key: None,
        tip_key: None,
    }];
    assert_eq!(a.active(2000).len(), 2);
    assert!(matches!(a.upcoming(2000)[0], ActivityRef::MiniGame(_)));
    validate_active_recommendations(&a, 2000).unwrap();
    a.side_stories[0].stages.pop();
    validate_active_recommendations(&a, 2000).unwrap();
    a.side_stories[0].stages.clear();
    assert!(validate_active_recommendations(&a, 2000).is_err());
    let s = ActivitySnapshot {
        data: a,
        source_url: "fixture".into(),
        fetched_at: 1000,
        expires_at: 2000,
        checked_at: 1500,
        stale: false,
        refresh_error: None,
    };
    assert!(!s.is_stale(1999));
    assert!(s.is_stale(2000));
}

#[test]
fn newer_weekly_override_is_explicit_and_rejects_outside_week() {
    let s = schedule(
        "[[tasks]]\ntype='Fight'\nstrategy='expert'\nparams={stage='Annihilation',times=2}\n",
    );
    let a = ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    let source = CopilotSnapshot::default();
    let d = BTreeMap::new();
    let n = BTreeMap::new();
    let proofs = BTreeMap::new();
    let statuses = BTreeMap::new();
    let rois = BTreeMap::new();
    let proof = planner_planning::annihilation::WeeklyProgress {
        current: 1800,
        total: 1800,
        observed_at: 1999,
    };
    let mut ctx = context(&a, None, &source, &d, &n, &proofs, &statuses, &rois);
    ctx.weekly_override = Some(&proof);
    let plan = prepare_daily(&s, 2000, &FrozenSources::default(), ctx).unwrap();
    assert!(plan.tasks.is_empty());
    assert!(plan.annihilation.unwrap().completed);
    let invalid = planner_planning::annihilation::WeeklyProgress {
        observed_at: 2001,
        ..proof
    };
    let mut ctx = context(&a, None, &source, &d, &n, &proofs, &statuses, &rois);
    ctx.weekly_override = Some(&invalid);
    assert!(prepare_daily(&s, 2000, &FrozenSources::default(), ctx).is_err());
}
#[test]
fn public_collection_prefetch_reuses_ordered_matching_and_complete_scope_gate() {
    let catalog = catalog();
    let activity = activity();
    let source = CopilotSnapshot {
        set_pages: vec![
            json!({"data":[{"id":1,"name":"测试活动 普通合集","creator_id":"7661"},{"id":2,"name":"测试活动 一摆到底","creator_id":"7661"},{"id":3,"name":"unrelated","creator_id":"7661"}],"has_next":false}),
        ],
        ..Default::default()
    };
    let ids = planner_planning::automatic::candidate_collection_ids(
        &source,
        &catalog,
        &activity,
        2000,
        &BTreeMap::new(),
    )
    .unwrap();
    assert_eq!(ids, [2, 1]);
    let (_, activity_id) =
        planner_planning::automatic::current_activity(&catalog, &activity, 2000, None).unwrap();
    let base = planner_planning::clearance::prepare_clearance(
        &[],
        &catalog,
        &activity,
        2000,
        Some(&activity_id),
    )
    .unwrap();
    let complete = BTreeMap::from([(
        base.plan.activity_id,
        base.plan.required.into_iter().collect(),
    )]);
    assert!(
        planner_planning::automatic::candidate_collection_ids(
            &CopilotSnapshot::default(),
            &catalog,
            &activity,
            2000,
            &complete
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn navigation_source_identity_changes_revision_and_roi_key_deterministically() {
    let c = catalog();
    let a = activity();
    let mut navigation = BTreeMap::from([(
        "event".into(),
        NavigationAssets {
            source: json!({"snapshot":"one","revision":"fixture"}),
            ..Default::default()
        },
    )]);
    let one = prepare_shops(&c, &a, 2000, &navigation, &[])
        .unwrap()
        .remove(0);
    let again = prepare_shops(&c, &a, 2000, &navigation, &[])
        .unwrap()
        .remove(0);
    assert_eq!(one.navigation_revision, again.navigation_revision);
    assert_eq!(reward_roi_key(&one), reward_roi_key(&again));
    navigation.get_mut("event").unwrap().source["snapshot"] = json!("two");
    let two = prepare_shops(&c, &a, 2000, &navigation, &[])
        .unwrap()
        .remove(0);
    assert_ne!(one.navigation_revision, two.navigation_revision);
    assert_ne!(reward_roi_key(&one), reward_roi_key(&two));
}

#[test]
fn retry_manifest_selects_failed_fight_without_completed_award() {
    let s = schedule(
        "[session]\nstartup={client_type='Official'}\n[[tasks]]\ntype='Award'\n[[tasks]]\ntype='Fight'\nparams={stage='1-7'}\n",
    );
    let selected = BTreeSet::from(["task:1".into()]);
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            pending: Some(&selected),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        p.tasks
            .iter()
            .map(|t| t.business_id.as_str())
            .collect::<Vec<_>>(),
        ["lifecycle:startup", "task:1"]
    );
    assert!(p.businesses.iter().all(|b| b.id != "task:0"));
    assert_eq!(p.businesses[1].dependencies, ["lifecycle:startup"]);
}

#[test]
fn retry_manifest_selects_reward_without_completed_fight() {
    let s = schedule(
        "[session]\nstartup={client_type='Official'}\n[[tasks]]\ntype='Fight'\nparams={stage='1-7'}\n",
    );
    let shops = prepare_shops(&catalog(), &activity(), 2000, &navigation(), &[]).unwrap();
    let selected = BTreeSet::from(["reward:event".into()]);
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            pending: Some(&selected),
            shops: &shops,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        p.tasks
            .iter()
            .map(|t| t.business_id.as_str())
            .collect::<Vec<_>>(),
        ["lifecycle:startup", "reward:event"]
    );
    assert!(matches!(p.businesses[1].kind, BusinessKind::Reward { .. }));
}

#[test]
fn expired_retry_reward_is_skipped_and_new_activity_is_excluded() {
    let s = schedule("[[tasks]]\ntype='Award'\n");
    let mut a = activity();
    let mut new_story = a.side_stories[0].clone();
    new_story.key = "new".into();
    new_story.window.starts_at = 3000;
    new_story.window.ends_at = 6000;
    a.side_stories.push(new_story);
    let frozen = vec![PreparationActivityScope {
        key: "SS".into(),
        name: "测试活动".into(),
        available_from: 1000,
        available_until: 3000,
        activity_ids: vec!["event".into()],
    }];
    let previous = vec![AdmittedBusiness {
        id: "reward:event".into(),
        kind: BusinessKind::Reward {
            fight_task_index: None,
            activity_id: "event".into(),
        },
        scope: BusinessScope::Occurrence,
        state: PreparedState::Ready,
        dependencies: vec![],
    }];
    let pending = BTreeSet::from(["reward:event".into()]);
    let source = CopilotSnapshot::default();
    let empty = BTreeMap::new();
    let nav = BTreeMap::new();
    let proofs = BTreeMap::new();
    let status = BTreeMap::new();
    let rois = BTreeMap::new();
    let mut ctx = context(&a, None, &source, &empty, &nav, &proofs, &status, &rois);
    ctx.previous_businesses = Some(&previous);
    ctx.frozen_activity_scope = Some(&frozen);
    ctx.pending = Some(&pending);
    let p = prepare_daily(&s, 4000, &FrozenSources::default(), ctx).unwrap();
    assert!(p.tasks.is_empty());
    assert_eq!(p.businesses.len(), 1);
    assert_eq!(
        p.businesses[0].state,
        PreparedState::Skipped {
            reason: "activity_expired".into()
        }
    );
    assert_eq!(p.activity_scope, frozen);
}

#[test]
fn processing_recipe_failure_keeps_shift_and_independent_award() {
    let s = schedule(
        "[[tasks]]\ntype='Infrast'\nprocessing={strategy={'甲'=['T4']}}\n[[tasks]]\ntype='Award'\n",
    );
    let inventory = inv(0);
    let bad_catalog = json!({});
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            processing: Some(ProcessingContext {
                catalog: &bad_catalog,
                catalog_commit: "x",
                inventory: &inventory,
                roster: None,
            }),
            manual_entry: Some("intent"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(p.processing_preparation_failed);
    assert!(p.orundum.is_none());
    assert_eq!(p.tasks.len(), 2);
    assert_eq!(p.failures[0].id, "task:0");
    assert!(matches!(
        p.businesses[0].state,
        PreparedState::Failed { .. }
    ));
    assert_eq!(p.businesses[1].state, PreparedState::Ready);
}

#[test]
fn unavailable_optional_annihilation_rescue_does_not_fail_main_fight() {
    let s = schedule("[[tasks]]\ntype='Fight'\nparams={stage='Annihilation',times=2}\n");
    let a = ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    let source = CopilotSnapshot::default();
    let empty = BTreeMap::new();
    let nav = BTreeMap::new();
    let proofs = BTreeMap::new();
    let status = BTreeMap::new();
    let rois = BTreeMap::new();
    let p = prepare_daily(
        &s,
        2000,
        &FrozenSources::default(),
        context(&a, None, &source, &empty, &nav, &proofs, &status, &rois),
    )
    .unwrap();
    assert_eq!(p.tasks.len(), 1);
    assert_eq!(p.businesses[0].state, PreparedState::Ready);
    assert!(p.failures.is_empty());
    let diagnostic = p
        .diagnostics
        .iter()
        .find(|d| d.kind == "annihilation:rescue")
        .unwrap();
    assert_eq!(diagnostic.owners, ["task:0"]);
}

#[test]
fn initially_inapplicable_task_is_absent_but_admitted_retry_is_explicitly_skipped() {
    let s = schedule(
        "[[tasks]]\ntype='Award'\nenabled=false\n[[tasks]]\ntype='Fight'\nenabled=false\nparams={stage='1-7'}\n",
    );
    let first =
        build_daily_plan(&s, 2000, &FrozenSources::default(), DailyInputs::default()).unwrap();
    assert!(first.businesses.is_empty());
    assert!(first.tasks.is_empty());
    let pending = BTreeSet::from(["task:0".into(), "task:1".into()]);
    let retry = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            pending: Some(&pending),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(retry.tasks.is_empty());
    assert_eq!(retry.businesses.len(), 2);
    assert!(retry.businesses.iter().all(|business| business.state
        == PreparedState::Skipped {
            reason: "task_not_applicable".into()
        }));
}

#[test]
fn ordinary_activity_rewards_follow_fight_before_shop_and_honor_configured_blacklist() {
    let s = schedule("[[tasks]]\ntype='Fight'\nparams={stage='1-7'}\n[[tasks]]\ntype='Award'");
    let mut shop = prepare_shops(
        &catalog(),
        &activity(),
        2000,
        &navigation(),
        &s.sidestory.shop_blacklist,
    )
    .unwrap()
    .remove(0);
    shop.shop_completed = true; // New currency may have been earned; not garbage yet.
    shop.navigation_status = NavigationStatus::Disabled; // A historical navigation failure must not permanently suppress a new attempt.
    shop.garbage = false;
    let p = build_daily_plan(
        &s,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            shops: &[shop.clone()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.shops.len(), 1);
    assert!(p.shops[0].after_fight_reward.is_some());
    assert_eq!(
        p.shops[0].purchase_params["params"]["event_shop"]["blacklist"],
        json!(["数据增补仪", "数据增补条", "家具零件"])
    );
    shop.garbage = true;
    assert!(phase(&shop, 0, 0).unwrap().is_none());
}
