mod support;
use planner_core::config::{Schedule, workspace::InfrastInventory};
use planner_planning::{
    Inventory, activity::*, copilot::CopilotSnapshot, daily::*, expert::*, farming::*,
    shop::garbage_materials,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use support::scheme as schedule;

#[test]
fn fixed_infrast_sends_the_recycling_station_roster_to_core() {
    let schedule = schedule(
        "['infrast']",
        "[infrast]\nfile='base.json'\nfacility_order=['Recycle','Dorm']",
    );
    let roster = json!({"plans":[{"rooms":{"recycle":[{"operators":["旅骨","国度"]}]}}]});
    let mut sources = FrozenSources::default();
    sources
        .documents
        .insert(schedule.tasks[0].file.clone().unwrap(), roster.clone());
    let plan = build_daily_plan(&schedule, 1795100000, &sources, DailyInputs::default()).unwrap();
    let task = plan
        .tasks
        .iter()
        .find(|t| t.task_type == "Infrast")
        .unwrap();
    assert_eq!(task.params["facility"], json!(["Recycle", "Dorm"]));
    assert_eq!(task.params["plan_index"], 0);
    let file = task.params["filename"]
        .as_str()
        .unwrap()
        .strip_prefix("@file:")
        .unwrap();
    assert!(matches!(&plan.attachments[file], Attachment::Json(doc) if doc == &roster));
}

fn prepare_recruit(stock: Option<&Value>, policy: &str) -> DailyPlan {
    let s = schedule("['recruit','rewards']", policy);
    let a = ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    prepare_daily(
        &s,
        1795100000,
        &FrozenSources::default(),
        FullDailyContext {
            previous_businesses: None,
            frozen_activity_scope: None,
            weekly_override: None,
            account: stock.map(|cultivate| PlayerSnapshot {
                cultivate,
                player_info: &Value::Null,
            }),
            activity: &a,
            catalog: None,
            processing_catalog: None,
            campaign_table: None,
            copilot: &CopilotSnapshot::default(),
            completed: &Default::default(),
            normal_observations: &[],
            navigation: &Default::default(),
            shop_proofs: &Default::default(),
            navigation_status: &Default::default(),
            claim_rois: &Default::default(),
            pending: None,
            manual_entry: None,
            sss_auto: None,
        },
    )
    .unwrap()
}
#[test]
fn recruitment_uses_core_reserve_independently_of_skland_inventory() {
    for stock in [
        None,
        Some(json!({"items":"bad"})),
        Some(json!({"items":[]})),
        Some(json!({"items":[{"id":"7001","count":100}]})),
    ] {
        let plan = prepare_recruit(stock.as_ref(), "");
        assert!(plan.failures.is_empty());
        let recruit = plan
            .tasks
            .iter()
            .find(|t| t.task_type == "Recruit")
            .unwrap();
        assert_eq!(plan.core.for_task("Recruit").unwrap()["times"], 4);
        assert_eq!(
            plan.core.for_task("Recruit").unwrap()["level3_recruitment_permit_reserve"],
            50
        );
        assert_eq!(
            plan.core.for_task("Recruit").unwrap()["confirm"],
            json!([3, 4, 5])
        );
        assert_eq!(
            plan.core.for_task("Recruit").unwrap()["preserve_tags"],
            json!(["支援机械"])
        );
        assert!(!recruit.params.contains_key("skip_robot"));
    }
}
#[test]
fn raw_recruit_times_admits_recruitment_without_a_skland_snapshot() {
    let plan = prepare_recruit(None, "[core.Recruit]\ntimes=0");
    assert!(plan.failures.is_empty());
    assert!(plan.tasks.iter().any(|t| t.task_type == "Recruit"));
    assert_eq!(plan.core.for_task("Recruit").unwrap()["times"], 0);
}

#[test]
fn native_recruitment_limit_and_reserve_do_not_require_inventory() {
    let plan = prepare_recruit(
        None,
        "[core.Recruit]\ntimes=2\npreserve_tags=['支援机械','元素']\nlevel3_recruitment_permit_reserve=0",
    );
    assert!(plan.tasks.iter().any(|task| task.task_type == "Recruit"));
    let params = plan.core.for_task("Recruit").unwrap();
    assert_eq!(params["times"], 2);
    assert_eq!(params["level3_recruitment_permit_reserve"], 0);
    assert_eq!(params["preserve_tags"], json!(["支援机械", "元素"]));
    assert!(plan.failures.is_empty());
}
#[test]
fn current_recruitment_retries_keep_native_limits_and_reject_retired_policy() {
    let s = schedule("['recruit']", "[core.Recruit]\ntimes=0");
    let stored = serde_json::to_value(&s).unwrap();
    let restored: Schedule = serde_json::from_value(stored.clone()).unwrap();
    let pending = ["task:0".into()].into();
    let plan = build_daily_plan(
        &restored,
        1795100000,
        &FrozenSources::default(),
        DailyInputs {
            pending: Some(&pending),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(plan.failures.is_empty());
    let recruit = plan
        .tasks
        .iter()
        .find(|t| t.task_type == "Recruit")
        .unwrap();
    assert!(!recruit.params.contains_key("times"));
    assert_eq!(plan.core.get("Recruit", "times"), Some(&json!(0)));
    let mut retired = serde_json::to_value(&plan).unwrap();
    retired["policy_version"] = 1.into();
    assert!(serde_json::from_value::<DailyPlan>(retired).is_err());
}
#[test]
fn chips_choose_the_open_stage_for_lowest_stock_instead_of_greatest_deficit() {
    use planner_core::config::FightPriority;
    let a = ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-16T12:00:00+08:00")
        .unwrap()
        .timestamp();
    let inv =
        Inventory::observe(&json!({"items":[{"id":"3261","count":5},{"id":"3251","count":0}]}))
            .unwrap();
    let p = FarmingPolicy {
        task_name: "farm".into(),
        garbage_activities: vec![],
        priority: vec![FightPriority::Chips],
        chip_targets: vec![("3261".into(), 50), ("3251".into(), 20)],
        purchase_certificate_target: 0,
        lmd_target: 0,
        skill_summary_targets: [0, 0, 0],
        material_targets: BTreeMap::new(),
        material_stages: vec![],
        fallback_stages: vec!["1-7".into()],
    };
    let d = decide_stock_farming(&a, &inv, now, &p).unwrap();
    assert_eq!(d.stage, "PR-B-1");
    assert_eq!(d.item_id.as_deref(), Some("3251"));
    assert_eq!(d.deficit, Some(20));
}
#[test]
fn configured_exclusions_share_farming_and_completion_goals() {
    use planner_core::config::{FightPriority, InventoryConfig, StockTarget};
    let story = SideStory {
        key: "ss".into(),
        name: "ss".into(),
        tip: String::new(),
        window: ActivityWindow {
            starts_at: 1,
            ends_at: 300,
            timezone_offset: 8,
        },
        stages: vec![
            RecommendedStage {
                display: "excluded".into(),
                value: "EV-1".into(),
                drop: "31033".into(),
            },
            RecommendedStage {
                display: "retired".into(),
                value: "EV-2".into(),
                drop: "30073".into(),
            },
            RecommendedStage {
                display: "best".into(),
                value: "EV-3".into(),
                drop: "搓玉效率1.6".into(),
            },
        ],
        minimum_required: None,
    };
    let inv =
        Inventory::observe(&json!({"items":[{"id":"31033","count":5},{"id":"30073","count":10}]}))
            .unwrap();
    let inv_cfg = InventoryConfig {
        materials: BTreeMap::from([
            ("T3".into(), StockTarget::Count(100)),
            ("31033".into(), StockTarget::Count(0)),
            ("30073".into(), StockTarget::Count(0)),
        ]),
        ..Default::default()
    };
    let goals = garbage_materials(&story, &inv_cfg, Some(&inv));
    assert!(goals.iter().all(|g| g.exempt && g.target == 0));
    let a = ActivityData {
        side_stories: vec![story],
        resource_collection: None,
        mini_games: vec![],
    };
    let mut p = FarmingPolicy {
        task_name: "farm".into(),
        garbage_activities: vec![],
        priority: vec![FightPriority::Chips],
        chip_targets: vec![],
        purchase_certificate_target: 0,
        lmd_target: 0,
        skill_summary_targets: [0, 0, 0],
        material_targets: inv_cfg.materials.clone(),
        material_stages: vec![],
        fallback_stages: vec!["1-7".into()],
    };
    // Both material stages are retired (target=0), so non-retired efficiency stage EV-3 is chosen.
    assert_eq!(decide_farming(&a, &inv, 100, &p).unwrap().stage, "EV-3");
    // Without efficiency stage, extreme fallback picks lowest-stock retired material EV-1 (5 < 10).
    let mut no_eff = a.clone();
    no_eff.side_stories[0].stages.pop();
    assert_eq!(
        decide_farming(&no_eff, &inv, 100, &p).unwrap().stage,
        "EV-1"
    );
    // Un-retiring 30073 makes EV-2 a live material goal and farming target.
    p.material_targets
        .insert("30073".into(), StockTarget::Count(100));
    let mut inv_cfg2 = inv_cfg;
    inv_cfg2
        .materials
        .insert("30073".into(), StockTarget::Count(100));
    assert_eq!(decide_farming(&a, &inv, 100, &p).unwrap().stage, "EV-2");
    assert!(
        garbage_materials(&a.side_stories[0], &inv_cfg2, Some(&inv))
            .iter()
            .any(|goal| !goal.exempt && goal.target == 100)
    );
}
#[test]
fn expert_uses_configured_material_lmd_and_hysteresis_thresholds() {
    let policy = InfrastInventory {
        rock_exit: 300,
        rock_enter: 350,
        device_exit: 50,
        device_enter: 79,
        lmd_min: 50000,
        gold_low: 800,
        gold_high: 2400,
        shards_low: 20,
        shards_high: 200,
    };
    let stock: BTreeMap<String, u64> = [
        ("30012".into(), 200),
        ("30062".into(), 80),
        ("4001".into(), 50000),
        ("3003".into(), 700),
        ("3141".into(), 150),
    ]
    .into();
    let files = ["normal", "three_gold", "orundum", "sell_only"]
        .map(|k| (k.into(), format!("{k}.json").into()))
        .into();
    let obs = InfrastObservation {
        depot: stock,
        mode: InfrastMode::Normal,
        recipe: None,
        queued_shards: 0,
        store_ts: 1,
    };
    assert_eq!(
        enter_orundum(&obs, "orundum.json".into(), &policy)
            .unwrap()
            .recipe,
        Some(ShardRecipe::Device)
    );
    assert_eq!(
        decide_infrast(&obs, &files, &policy).unwrap().mode,
        InfrastMode::ThreeGold
    );
    let s = schedule(
        "['infrast']",
        "[infrast.plans]\nnormal='normal.json'\nthree_gold='three_gold.json'\norundum='orundum.json'\nsell_only='sell_only.json'\n[infrast.inventory]\ngold_low=800\ngold_high=2400\nshards_high=200",
    );
    let mut sources = FrozenSources::default();
    for path in s.tasks[0].files.values() {
        sources
            .documents
            .insert(path.clone(), json!({"plans":[{}]}));
    }
    let plan = build_daily_plan(
        &s,
        1795100000,
        &sources,
        DailyInputs {
            observation: Some(&obs),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(plan.decisions[0].mode, InfrastMode::ThreeGold);
}

#[test]
fn excluded_farming_cannot_return_through_efficiency_recommendations() {
    use planner_core::config::{FightPriority, StockTarget};
    let mut story = SideStory {
        key: "ss".into(),
        name: "ss".into(),
        tip: String::new(),
        window: ActivityWindow {
            starts_at: 1,
            ends_at: 300,
            timezone_offset: 8,
        },
        stages: vec![
            RecommendedStage {
                display: "retired".into(),
                value: "EV-1".into(),
                drop: "30073".into(),
            },
            RecommendedStage {
                display: "best".into(),
                value: "EV-1".into(),
                drop: "搓玉效率2.0".into(),
            },
        ],
        minimum_required: None,
    };
    let stock = Inventory::observe(&json!({"items":[{"id":"30013","count":200}]})).unwrap();
    let policy = FarmingPolicy {
        task_name: "farm".into(),
        garbage_activities: vec![],
        priority: vec![FightPriority::Chips],
        chip_targets: vec![],
        purchase_certificate_target: 0,
        lmd_target: 0,
        skill_summary_targets: [0, 0, 0],
        material_targets: BTreeMap::from([
            ("T3".into(), StockTarget::Count(100)),
            ("30073".into(), StockTarget::Count(0)),
        ]),
        material_stages: vec![],
        fallback_stages: vec!["1-7".into()],
    };
    // With only retired EV-1 (also tagged with efficiency), extreme fallback falls back to lowest-stock EV-1, NOT efficiency.
    let only_retired = ActivityData {
        side_stories: vec![story.clone()],
        resource_collection: None,
        mini_games: vec![],
    };
    let d = decide_farming(&only_retired, &stock, 100, &policy).unwrap();
    assert_eq!(d.stage, "EV-1");
    assert_eq!(d.drop.as_deref(), Some("30073"));
    // Once a non-excluded stocked material EV-2 exists, excluded EV-1 cannot sneak back via efficiency; EV-2 is chosen.
    story.stages.push(RecommendedStage {
        display: "stocked".into(),
        value: "EV-2".into(),
        drop: "30013".into(),
    });
    let with_allowed = ActivityData {
        side_stories: vec![story],
        resource_collection: None,
        mini_games: vec![],
    };
    assert_eq!(
        decide_farming(&with_allowed, &stock, 100, &policy)
            .unwrap()
            .stage,
        "EV-2"
    );
}
