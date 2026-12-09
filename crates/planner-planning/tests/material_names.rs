mod support;
use planner_core::config::{OrderedTargets, Schedule};
use planner_planning::catalog::resolve_schedule_items;
use serde_json::{Value, json};
fn schedule() -> Schedule {
    support::scheme("['fight','rewards']", "[fight]\nannihilation=false")
}
fn items() -> Value {
    json!({"items":{
        "30012":{"name":"固源岩","rarity":"TIER_2"},
        "30062":{"name":"装置","rarity":"TIER_2"},
        "30013":{"name":"固源岩组","rarity":"TIER_3"},
        "3211":{"name":"先锋芯片"},
        "3221":{"name":"近卫芯片"},
        "30073":{"name":"扭转醇","rarity":"TIER_3"},
        "30083":{"name":"轻锰矿","rarity":"TIER_3"},
        "30093":{"name":"研磨石","rarity":"TIER_3"},
        "30103":{"name":"RMA70-12","rarity":"TIER_3"},
        "31033":{"name":"晶体元件","rarity":"TIER_3"},
        "31053":{"name":"化合切削液","rarity":"TIER_3"},
        "30084":{"name":"三水锰矿","rarity":"TIER_4"},
        "30094":{"name":"五水研磨石","rarity":"TIER_4"},
        "30064":{"name":"改量装置","rarity":"TIER_4"},
        "30074":{"name":"白马醇","rarity":"TIER_4"},
        "30024":{"name":"糖聚块","rarity":"TIER_4"},
        "30034":{"name":"聚酸酯块","rarity":"TIER_4"},
        "30104":{"name":"RMA70-24","rarity":"TIER_4"},
        "30125":{"name":"双极纳米片","rarity":"TIER_5"},
        "30135":{"name":"D32钢","rarity":"TIER_5"}
    }})
}
#[test]
fn names_resolve_to_inventory_ids_without_changing_configuration_or_chip_priority() {
    let mut original = schedule();
    original.inventory.chips = OrderedTargets(vec![("近卫芯片".into(), 8), ("先锋芯片".into(), 4)]);
    original.tasks[0].material_stages = Some(planner_core::config::OrderedStringMap(vec![
        ("晶体元件".into(), "R8-11".into()),
        ("化合切削液".into(), "12-17".into()),
    ]));
    let resolved = resolve_schedule_items(&original, &items()).unwrap();
    assert_eq!(
        resolved.inventory.chips.0,
        vec![("3221".into(), 8), ("3211".into(), 4)]
    );
    assert_eq!(
        resolved.tasks[0].material_stages.as_ref().unwrap().0,
        vec![
            ("31033".into(), "R8-11".into()),
            ("31053".into(), "12-17".into()),
        ]
    );
    assert_eq!(original.inventory.chips.0[0].0, "近卫芯片");
}
#[test]
fn unknown_ambiguous_and_wrong_kind_targets_fail_before_execution() {
    let mut config = schedule();
    config.inventory.materials.insert(
        "不存在".into(),
        planner_core::config::StockTarget::Count(10),
    );
    assert!(resolve_schedule_items(&config, &items()).is_err());
    config.inventory.materials.remove("不存在");
    config.inventory.materials.insert(
        "固源岩组".into(),
        planner_core::config::StockTarget::Count(10),
    );
    let mut duplicate = items();
    duplicate["items"]["other"] = json!({"name":"固源岩组"});
    assert!(resolve_schedule_items(&config, &duplicate).is_err());
    config.inventory.chips = OrderedTargets(vec![("固源岩组".into(), 1)]);
    assert!(resolve_schedule_items(&config, &items()).is_err());
}
#[test]
fn resolved_execution_ids_can_be_used_again_without_the_item_table() {
    let original = schedule();
    assert!(resolve_schedule_items(&original, &Value::Null).is_err());
    let resolved = resolve_schedule_items(&original, &items()).unwrap();
    let again = resolve_schedule_items(&resolved, &Value::Null).unwrap();
    assert_eq!(resolved.inventory.materials, again.inventory.materials);
}
#[test]
fn an_unresolved_name_blocks_fight_but_preserves_independent_rewards() {
    use planner_planning::{
        activity::ActivityData,
        copilot::CopilotSnapshot,
        daily::{FrozenSources, FullDailyContext, prepare_daily},
    };
    let mut schedule = schedule();
    schedule.inventory.materials.insert(
        "不存在".into(),
        planner_core::config::StockTarget::Count(10),
    );
    let activity = ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    let plan = prepare_daily(
        &schedule,
        1795100000,
        &FrozenSources::default(),
        FullDailyContext {
            previous_businesses: None,
            frozen_activity_scope: None,
            weekly_override: None,
            account: None,
            activity: &activity,
            catalog: None,
            processing_catalog: Some(&json!({"item_table":items()})),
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
    .unwrap();
    assert!(
        plan.failures
            .iter()
            .any(|v| v.id == "task:0" && v.reason.contains("不存在"))
    );
    assert_eq!(
        plan.tasks
            .iter()
            .map(|v| v.task_type.as_str())
            .collect::<Vec<_>>(),
        ["StartUp", "Award", "CloseDown"]
    );
}

#[test]
fn public_chinese_inventory_goal_reaches_the_compiled_farming_decision() {
    use planner_planning::{Inventory, activity::*, daily::*};
    let scheme = support::scheme(
        "['fight']",
        "[fight]\nannihilation=false\n[inventory.materials]\nT3=200",
    );
    let schedule = resolve_schedule_items(&scheme, &items()).unwrap();
    assert_eq!(
        schedule.inventory.materials["30073"],
        planner_core::config::StockTarget::Count(0)
    );
    let activity = ActivityData {
        side_stories: vec![SideStory {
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
                    display: "TL-8".into(),
                    value: "TL-8".into(),
                    drop: "30013".into(),
                },
                RecommendedStage {
                    display: "TL-9".into(),
                    value: "TL-9".into(),
                    drop: "搓玉效率1.6".into(),
                },
            ],
            minimum_required: None,
        }],
        resource_collection: None,
        mini_games: vec![],
    };
    let stock = Inventory::observe(&json!({"items":[{"id":"30013","count":150}]})).unwrap();
    let plan = build_daily_plan(
        &schedule,
        100,
        &FrozenSources::default(),
        DailyInputs {
            inventory: Some(&stock),
            activity: Some(&activity),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        plan.tasks
            .iter()
            .find(|task| task.task_type == "Fight")
            .unwrap()
            .params["stage"],
        "TL-8"
    );
    assert_eq!(plan.farming[0].target, Some(200));
    assert_eq!(plan.farming[0].deficit, Some(50));
}
