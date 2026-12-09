mod support;
#[path = "support/tasks.rs"]
mod tasks;
use planner_planning::{activity::*, daily::*, expert::*, farming::*, processing::*, *};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
use support::scheme;
use tasks::schedule;
fn inventory_policy() -> planner_core::config::workspace::InfrastInventory {
    scheme("['rewards']", "").infrast_inventory.unwrap()
}
fn inventory(values: &[(&str, u64)]) -> Inventory {
    Inventory::observe(&json!({"items":values.iter().map(|(id,count)|json!({"id":id,"count":count})).collect::<Vec<_>>()})).unwrap()
}
fn files() -> BTreeMap<String, PathBuf> {
    ["normal", "three_gold", "orundum", "sell_only"]
        .map(|s| (s.to_string(), PathBuf::from(format!("{s}.json"))))
        .into()
}
fn stocks(values: &[(&str, u64)]) -> BTreeMap<String, u64> {
    values.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}
fn infrast_observation(
    depot: BTreeMap<String, u64>,
    mode: InfrastMode,
    recipe: Option<ShardRecipe>,
    queued_shards: u64,
) -> InfrastObservation {
    InfrastObservation {
        depot,
        mode,
        recipe,
        queued_shards,
        store_ts: 1,
    }
}
fn no_activity() -> ActivityData {
    ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    }
}
fn at(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp()
}
fn story(key: &str, ends: i64, stages: &[(&str, &str)]) -> SideStory {
    SideStory {
        key: key.into(),
        name: key.into(),
        tip: "".into(),
        window: ActivityWindow {
            starts_at: 1,
            ends_at: ends,
            timezone_offset: 8,
        },
        stages: stages
            .iter()
            .map(|(stage, drop)| RecommendedStage {
                display: stage.to_string(),
                value: stage.to_string(),
                drop: drop.to_string(),
            })
            .collect(),
        minimum_required: None,
    }
}
fn policy() -> FarmingPolicy {
    use planner_core::config::{FightPriority, StockTarget};
    FarmingPolicy {
        task_name: "farm".into(),
        garbage_activities: vec![],
        priority: vec![
            FightPriority::Chips,
            FightPriority::PurchaseCertificates,
            FightPriority::Materials,
            FightPriority::Lmd,
            FightPriority::SkillSummaries,
        ],
        chip_targets: vec![],
        purchase_certificate_target: 0,
        lmd_target: 0,
        skill_summary_targets: [0, 0, 0],
        material_targets: BTreeMap::from([
            ("T1".into(), StockTarget::Count(100)),
            ("T2".into(), StockTarget::Count(100)),
            ("T3".into(), StockTarget::Count(100)),
        ]),
        material_stages: vec![],
        fallback_stages: vec!["1-7".into()],
    }
}
fn inv_targets(entries: &[(&str, u64)]) -> planner_core::config::InventoryConfig {
    use planner_core::config::{InventoryConfig, StockTarget};
    InventoryConfig {
        materials: entries
            .iter()
            .map(|(k, v)| ((*k).to_string(), StockTarget::Count(*v)))
            .collect(),
        ..Default::default()
    }
}
#[test]
fn inventory_is_complete_only_after_all_items_validate() {
    for bad in [
        json!({}),
        json!({"items":null}),
        json!({"items":[{"id":"1","count":-1}]}),
        json!({"items":[{"id":"1","count":1.5}]}),
        json!({"items":[{"id":"1","count":true}]}),
        json!({"items":[{"id":"1","count":0},{"id":"1","count":2}]}),
        json!({"items":[{"id":"1","count":"１"}]}),
    ] {
        assert!(Inventory::observe(&bad).is_err());
    }
    let inv = Inventory::observe(&json!({"items":[{"id":"1","count":"20"}]})).unwrap();
    assert_eq!(inv.count("1"), 20);
    assert_eq!(inv.count("absent"), 0);
}
#[test]
fn base_thresholds_keep_hysteresis_and_never_automatically_enter_orundum() {
    for (current, gold, shards, expected) in [
        (InfrastMode::Normal, 499, 0, InfrastMode::ThreeGold),
        (InfrastMode::Normal, 500, 0, InfrastMode::Normal),
        (InfrastMode::ThreeGold, 2000, 0, InfrastMode::ThreeGold),
        (InfrastMode::ThreeGold, 2001, 0, InfrastMode::Normal),
        (InfrastMode::Normal, 1000, 101, InfrastMode::SellOnly),
        (InfrastMode::SellOnly, 499, 10, InfrastMode::SellOnly),
        (InfrastMode::SellOnly, 499, 9, InfrastMode::ThreeGold),
        (InfrastMode::SellOnly, 500, 9, InfrastMode::Normal),
    ] {
        let decision = decide_infrast(
            &infrast_observation(
                stocks(&[("3003", gold), ("3141", shards)]),
                current,
                None,
                0,
            ),
            &files(),
            &inventory_policy(),
        )
        .unwrap();
        assert_eq!(decision.mode, expected);
    }
}
#[test]
fn orundum_uses_only_actual_recipe_and_checks_exit_before_gold() {
    let stock = stocks(&[("30012", 199), ("4001", 100000)]);
    let d = decide_infrast(
        &infrast_observation(
            stock.clone(),
            InfrastMode::Orundum,
            Some(ShardRecipe::Orirock),
            0,
        ),
        &files(),
        &inventory_policy(),
    )
    .unwrap();
    assert_eq!(d.mode, InfrastMode::Orundum);
    assert_eq!(d.recipe, Some(ShardRecipe::Orirock));
    assert!(
        decide_infrast(
            &infrast_observation(
                stock.clone(),
                InfrastMode::Orundum,
                Some(ShardRecipe::Device),
                0
            ),
            &files(),
            &inventory_policy()
        )
        .is_err()
    );
    assert!(
        decide_infrast(
            &infrast_observation(stock, InfrastMode::Orundum, None, 0),
            &files(),
            &inventory_policy()
        )
        .is_err()
    );
    let stock = stocks(&[("30062", 49), ("30012", 0), ("4001", 100000), ("3141", 101)]);
    assert_eq!(
        decide_infrast(
            &infrast_observation(
                stock.clone(),
                InfrastMode::Orundum,
                Some(ShardRecipe::Device),
                0
            ),
            &files(),
            &inventory_policy()
        )
        .unwrap()
        .mode,
        InfrastMode::SellOnly
    );
}
#[test]
fn expert_missing_stock_is_an_error_and_file_set_is_exact() {
    assert!(matches!(
        decide_infrast(
            &infrast_observation(BTreeMap::new(), InfrastMode::Normal, None, 0),
            &files(),
            &inventory_policy()
        ),
        Err(Error::MissingStock(_))
    ));
    let mut f = files();
    f.remove("normal");
    assert!(
        decide_infrast(
            &infrast_observation(stocks(&[("3141", 101)]), InfrastMode::Normal, None, 0),
            &f,
            &inventory_policy()
        )
        .is_err()
    );
}
#[test]
fn observes_actual_products_and_accepts_old_store_ts_without_guessing() {
    let c = json!({"items":[{"id":"3003","count":200}]});
    let p = json!({"status":{"storeTs":1},"building":{"manufactures":[{"formulaId":1},{"formulaId":1},{"formulaId":2},{"formulaId":2}],"tradings":[{"strategy":"O_GOLD"},{"strategy":"O_GOLD"}]},"manufactureFormulaInfoMap":{"1":{"itemId":"3003"},"2":{"itemId":"2003"}}});
    let o = observe_infrast(&c, &p, 1000000).unwrap();
    assert_eq!(o.mode, InfrastMode::Normal);
    let mut bad = p.clone();
    bad["status"]["storeTs"] = json!(1000001);
    assert!(observe_infrast(&c, &bad, 1000000).is_err());
    bad = p.clone();
    bad["building"]["tradings"] = json!([]);
    assert!(observe_infrast(&c, &bad, 1000000).is_err());
}
#[test]
fn full_shard_queue_continues_with_empty_depot_without_reselecting_recipe() {
    let schedule = schedule(
        "[[tasks]]\ntype='Infrast'\nstrategy='expert'\nparams={facility=['Mfg'],mode=10000}\nfiles={normal='n.json',three_gold='g.json',orundum='o.json',sell_only='s.json'}\n",
    );
    let account = json!({
        "status":{"storeTs":10},
        "building":{
            "manufactures":[{"formulaId":"gold"},{"formulaId":"gold"},{"formulaId":"record"},{"formulaId":"shard","remain":99}],
            "tradings":[{"strategy":"O_GOLD"},{"strategy":"O_DIAMOND"}]
        },
        "manufactureFormulaInfoMap":{
            "gold":{"itemId":"3003"},
            "record":{"itemId":"2003"},
            "shard":{"itemId":"3141","costs":[{"id":"30012","count":2}]}
        }
    });
    let cultivation = json!({"items":[{"id":"4001","count":100000},{"id":"30062","count":180}]});
    let observation = observe_infrast(&cultivation, &account, 20).unwrap();
    let mut sources = FrozenSources::default();
    sources.documents.insert(
        schedule.tasks[0].files["orundum"].clone(),
        json!({"plans":[{}]}),
    );
    let plan = build_daily_plan(
        &schedule,
        20,
        &sources,
        DailyInputs {
            observation: Some(&observation),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(plan.decisions[0].recipe, Some(ShardRecipe::Orirock));
    assert_eq!(plan.tasks[0].params["replenish"], true);
    assert!(!plan.tasks[0].params.contains_key("planner_shard_recipe"));
}

#[test]
fn observes_shard_formula_unambiguously() {
    let c = json!({"items":[]});
    let mut p = json!({"status":{"storeTs":10},"building":{"manufactures":[{"formulaId":"gold"},{"formulaId":"gold"},{"formulaId":"record"},{"formulaId":"shard","remain":98}],"tradings":[{"strategy":"O_GOLD"},{"strategy":"O_DIAMOND"}]},"manufactureFormulaInfoMap":{"gold":{"itemId":"3003"},"record":{"itemId":"2003"},"shard":{"itemId":"3141","costs":[{"id":"30062"}]}}});
    assert_eq!(
        observe_infrast(&c, &p, 20).unwrap().recipe,
        Some(ShardRecipe::Device)
    );
    assert_eq!(observe_infrast(&c, &p, 20).unwrap().queued_shards, 98);
    let mut invalid = p.clone();
    invalid["building"]["manufactures"][3]["remain"] = json!(-1);
    assert!(observe_infrast(&c, &invalid, 20).is_err());
    p["manufactureFormulaInfoMap"]["shard"]["costs"] = json!([{"id":"30012"},{"id":"30062"}]);
    assert!(observe_infrast(&c, &p, 20).is_err());
}
#[test]
fn activity_parser_keeps_kinds_offsets_and_half_open_boundaries() {
    let window = json!({"UtcStartTime":"2026/01/01 12:00:00","UtcExpireTime":"2026/01/02 04:00:00","TimeZone":8,"StageName":"Event","Tip":"tip"});
    let doc = json!({"Official":{"sideStoryStage":{"SS":{"Activity":window,"Stages":[{"Display":"A","Value":"A","Drop":"30012"}]}},"resourceCollection":null,"miniGame":[]}});
    let data = parse_activity_data(&doc).unwrap();
    let s = &data.side_stories[0];
    assert_eq!(
        s.window.status(at("2026-01-01T12:00:00+08:00")),
        ActivityStatus::Active
    );
    assert_eq!(
        s.window.status(at("2026-01-02T04:00:00+08:00")),
        ActivityStatus::Ended
    );
    assert!(parse_activity_data(&json!({"Official":{"sideStoryStage":{}}})).is_err());
}
#[test]
fn earliest_active_event_and_blacklist_precede_stock_and_efficiency() {
    let mut a = no_activity();
    a.side_stories = vec![
        story("later", 500, &[("L", "30012")]),
        story(
            "earlier",
            300,
            &[
                ("black", "30073"),
                ("one", "30012"),
                ("two", "30021"),
                ("best", "搓玉效率 1.6"),
            ],
        ),
    ];
    let mut policy = policy();
    policy
        .material_targets
        .insert("30073".into(), planner_core::config::StockTarget::Count(0));
    let d = decide_farming(
        &a,
        &inventory(&[("30012", 40), ("30021", 20)]),
        100,
        &policy,
    )
    .unwrap();
    assert_eq!(d.stage, "two");
    assert_eq!(d.activity_key.as_deref(), Some("earlier"));
    let d = decide_farming(
        &a,
        &inventory(&[("30012", 100), ("30021", 100)]),
        100,
        &policy,
    )
    .unwrap();
    assert_eq!(d.stage, "best");
}
#[test]
fn missing_efficiency_uses_the_least_stocked_allowed_activity_material() {
    let mut activity = no_activity();
    activity.side_stories = vec![story(
        "DS",
        300,
        &[("DS-8", "31093"), ("DS-7", "31013"), ("DS-6", "30053")],
    )];
    validate_active_recommendations(&activity, 100).unwrap();

    let stock = inventory(&[("31093", 180), ("31013", 140), ("30053", 160)]);
    let mut policy = policy();
    assert_eq!(
        decide_farming(&activity, &stock, 100, &policy)
            .unwrap()
            .stage,
        "DS-7"
    );
    policy
        .material_targets
        .insert("31013".into(), planner_core::config::StockTarget::Count(0));
    let decision = decide_farming(&activity, &stock, 100, &policy).unwrap();
    assert_eq!(decision.stage, "DS-6");
    assert_eq!(decision.drop.as_deref(), Some("30053"));
    assert_eq!(decision.activity_key.as_deref(), Some("DS"));
    assert_eq!(decision.deficit, None);
}
#[test]
fn efficiency_compares_exact_decimals_and_rejects_bad_active_data() {
    let mut a = no_activity();
    a.side_stories = vec![story(
        "ss",
        300,
        &[
            ("m", "30012"),
            ("lower", "搓玉效率1.00000000000000000001"),
            ("higher", "搓玉效率1.00000000000000000002"),
        ],
    )];
    assert_eq!(
        decide_farming(&a, &inventory(&[("30012", 100)]), 100, &policy())
            .unwrap()
            .stage,
        "higher"
    );
    a.side_stories[0].stages[1].drop = "搓玉效率 0".into();
    assert!(decide_farming(&a, &inventory(&[("30012", 100)]), 100, &policy()).is_err());
    a.side_stories[0].stages.clear();
    assert!(decide_farming(&a, &inventory(&[]), 100, &policy()).is_err());
}
#[test]
fn calendar_changes_at_four_and_all_open_window_is_half_open() {
    let mut a = no_activity();
    let before = at("2026-11-17T03:59:59+08:00");
    let after = before + 1;
    assert!(stage_open_by_calendar(&a, "PR-A-1", before).unwrap());
    assert!(!stage_open_by_calendar(&a, "PR-A-1", after).unwrap());
    a.resource_collection = Some(ResourceCollection {
        window: ActivityWindow {
            starts_at: after,
            ends_at: after + 10,
            timezone_offset: 8,
        },
        tip: "".into(),
        is_resource_collection: true,
    });
    assert!(stage_open_by_calendar(&a, "PR-A-1", after).unwrap());
    assert!(!stage_open_by_calendar(&a, "PR-A-1", after + 10).unwrap());
    assert!(stage_open_by_calendar(&a, "CE-7", after).is_err());
}
#[test]
fn vouchers_follow_open_chips_and_require_garbage_time_and_an_open_ap_stage() {
    let monday = at("2026-11-16T12:00:00+08:00");
    let mut p = policy();
    p.chip_targets = vec![("3261".into(), 20)];
    p.purchase_certificate_target = 2000;
    let mut activity = no_activity();
    activity.side_stories.push(story(
        "ss",
        monday + 86400,
        &[("EV-8", "30013"), ("EV-8", "搓玉效率1.2")],
    ));
    let low = inventory(&[("4006", 1999)]);
    assert_eq!(
        decide_farming(&activity, &low, monday, &p).unwrap().stage,
        "EV-8"
    );
    p.garbage_activities.push("ss".into());
    assert_eq!(
        decide_farming(&activity, &low, monday, &p).unwrap().stage,
        "PR-A-1"
    );
    let chips = inventory(&[("3261", 20), ("4006", 1999)]);
    let voucher = decide_farming(&activity, &chips, monday, &p).unwrap();
    assert_eq!((voucher.stage.as_str(), voucher.deficit), ("AP-5", Some(1)));
    assert_eq!(
        decide_farming(&activity, &chips, monday + 86400, &p)
            .unwrap()
            .stage,
        "1-7"
    );
    assert_eq!(
        decide_farming(
            &activity,
            &inventory(&[("3261", 20), ("4006", 2000)]),
            monday,
            &p
        )
        .unwrap()
        .stage,
        "1-7"
    );
}
#[test]
fn chips_choose_lowest_current_stock_before_fallback_order() {
    let a = no_activity();
    let now = at("2026-11-16T12:00:00+08:00");
    let mut p = policy();
    p.chip_targets = vec![("3261".into(), 50), ("3231".into(), 20)];
    let d = decide_stock_farming(&a, &inventory(&[("3261", 5), ("3231", 0)]), now, &p).unwrap();
    assert_eq!(d.item_id.as_deref(), Some("3231"));
    assert_eq!(d.deficit, Some(20));
    let mut p2 = policy();
    p2.fallback_stages = vec!["CE-6".into(), "AP-5".into(), "1-7".into()];
    let d = decide_stock_farming(&a, &inventory(&[]), now, &p2).unwrap();
    assert_eq!(d.stage, "AP-5");
    p2.fallback_stages = vec!["CE-6".into()];
    assert_eq!(
        decide_stock_farming(&a, &inventory(&[]), now, &p2).unwrap_err(),
        Error::FallbackUnavailable
    );
}
#[test]
fn non_activity_priority_drives_vouchers_materials_lmd_skill_summaries_and_fallback() {
    use planner_core::config::{FightPriority, StockTarget};
    use planner_planning::farming::equivalent_skill_summary_t3;
    // Tuesday: CE-6 (2,4,6,7) and CA-5 (2,3,5,7) open; AP-5 (1,4,6,7) closed.
    let tuesday = at("2026-11-17T12:00:00+08:00");
    // Sunday: AP-5, CE-6, CA-5 all open.
    let sunday = at("2026-11-22T12:00:00+08:00");
    let a = no_activity();
    let mut p = policy();
    p.priority = vec![
        FightPriority::PurchaseCertificates,
        FightPriority::Materials,
        FightPriority::Lmd,
        FightPriority::SkillSummaries,
    ];
    p.purchase_certificate_target = 2000;
    p.lmd_target = 1_000_000;
    p.skill_summary_targets = [50, 50, 100];
    p.material_targets = BTreeMap::from([
        ("T3".into(), StockTarget::Count(100)),
        ("30012".into(), StockTarget::Infinity),
    ]);
    p.material_stages = vec![
        ("31033".into(), "R8-11".into()),
        ("31053".into(), "12-17".into()),
        ("30012".into(), "1-7".into()), // +inf must NOT trigger material farming
    ];

    // On Sunday, purchase certificates come before materials, LMD, and skill summaries.
    let low_all = inventory(&[("4006", 1000), ("31033", 40), ("31053", 30), ("4001", 100)]);
    let d = decide_stock_farming(&a, &low_all, sunday, &p).unwrap();
    assert_eq!(d.stage, "AP-5");
    assert_eq!(d.deficit, Some(1000));

    // On Tuesday (AP-5 closed), falls through to materials -> picks lower stock 12-17 (30 < 40).
    let d = decide_stock_farming(&a, &low_all, tuesday, &p).unwrap();
    assert_eq!(d.stage, "12-17");
    assert_eq!(d.item_id.as_deref(), Some("31053"));
    assert_eq!(d.deficit, Some(70));

    // Equal stock breaks ties by material_stages config order (晶体元件 R8-11 first).
    let tie = inventory(&[("4006", 2000), ("31033", 40), ("31053", 40)]);
    let d = decide_stock_farming(&a, &tie, sunday, &p).unwrap();
    assert_eq!(d.stage, "R8-11");

    // Once vouchers and materials are satisfied (30012 is +inf so skipped), LMD runs CE-6.
    let need_lmd = inventory(&[
        ("4006", 2000),
        ("31033", 100),
        ("31053", 100),
        ("4001", 900_000),
    ]);
    let d = decide_stock_farming(&a, &need_lmd, sunday, &p).unwrap();
    assert_eq!(d.stage, "CE-6");
    assert_eq!(d.deficit, Some(100_000));

    // Skill summary equivalent T3: s1=50(0), s2=50(0), s3=95 -> equiv=95 < 100 -> CA-5.
    let need_skill = inventory(&[
        ("4006", 2000),
        ("31033", 100),
        ("31053", 100),
        ("4001", 1_000_000),
        ("3301", 50),
        ("3302", 50),
        ("3303", 95),
    ]);
    let d = decide_stock_farming(&a, &need_skill, sunday, &p).unwrap();
    assert_eq!(d.stage, "CA-5");
    assert_eq!(d.stock, Some(95));
    assert_eq!(d.deficit, Some(5));

    // Clamping: s1=0 (< keep 50) does NOT drag down s2=65 (+15 -> +5 T3) + s3=95 -> equiv=100 -> fallback 1-7!
    assert_eq!(equivalent_skill_summary_t3(0, 65, 95, [50, 50, 100]), 100);
    // Invariance under Deer padding (3x T1 -> 1x T2, 3x T2 -> 1x T3) while above keep+buffer:
    let before = equivalent_skill_summary_t3(110, 110, 80, [50, 50, 100]);
    let after_pad1 = equivalent_skill_summary_t3(107, 111, 80, [50, 50, 100]);
    let after_pad2 = equivalent_skill_summary_t3(107, 108, 81, [50, 50, 100]);
    assert_eq!(before, after_pad1);
    assert_eq!(before, after_pad2);

    let enough_skill = inventory(&[
        ("4006", 2000),
        ("31033", 100),
        ("31053", 100),
        ("4001", 1_000_000),
        ("3301", 0),
        ("3302", 65),
        ("3303", 95),
    ]);
    let d = decide_stock_farming(&a, &enough_skill, sunday, &p).unwrap();
    assert_eq!(d.stage, "1-7");
}
fn catalog() -> Value {
    json!({"item_table":{"items":{"purple":{"name":"紫料","rarity":"TIER_4","itemType":"MATERIAL"},"orange":{"name":"橙料","rarity":"TIER_5","itemType":"MATERIAL"}}},"building_data":{"workshopFormulas":{"p":{"formulaId":"p","formulaType":"F_EVOLVE","itemId":"purple","sortId":1,"costs":[{"id":"raw","count":2},{"id":"raw","count":1}],"goldCost":100,"count":1},"o":{"formulaId":"o","formulaType":"F_EVOLVE","itemId":"orange","sortId":2,"costs":[{"id":"purple","count":2}],"goldCost":200,"count":1}}}})
}
#[test]
fn processing_fills_lower_tiers_first_using_skland_balances() {
    let recipes = material_recipes(&catalog(), &inv_targets(&[("T4", 20), ("T5", 10)])).unwrap();
    assert_eq!(recipes[0].item_id, "purple");
    assert_eq!(recipes[0].costs["raw"], 3);
    assert_eq!(recipes[0].costs["4001"], 100);
    assert!(next_recipe(&recipes, &stocks(&[("4001", 1000)])).is_none());
    let sparse = stocks(&[("4001", 1000), ("purple", 5)]);
    assert_eq!(next_recipe(&recipes, &sparse).unwrap().item_id, "orange");
    let stock = stocks(&[("4001", 1000), ("purple", 5), ("orange", 0), ("raw", 100)]);
    assert_eq!(next_recipe(&recipes, &stock).unwrap().item_id, "purple");
    assert_eq!(stock["purple"], 5);
}
#[test]
fn processing_strategies_accept_exclusions_and_reject_unknown_tokens() {
    let recipes = material_recipes(&catalog(), &inv_targets(&[("T4", 0), ("T5", 0)])).unwrap();
    assert_eq!(
        allowed_items(&recipes, Some(&["-T4".into()])).unwrap(),
        vec!["orange"]
    );
    assert!(allowed_items(&recipes, Some(&[])).unwrap().is_empty());
    assert_eq!(allowed_items(&recipes, None).unwrap().len(), 2);
    assert!(allowed_items(&recipes, Some(&["unknown".into()])).is_err());
    assert!(material_recipes(&catalog(), &inv_targets(&[("不存在", 1)])).is_err());
}
#[test]
fn processing_rejects_duplicate_outputs_and_cycles() {
    let mut malicious = catalog();
    malicious["item_table"]["items"]["../evil"] =
        malicious["item_table"]["items"]["purple"].clone();
    malicious["building_data"]["workshopFormulas"]["p"]["itemId"] = json!("../evil");
    assert!(material_recipes(&malicious, &inv_targets(&[("T4", 20)])).is_err());
    let mut data = catalog();
    data["building_data"]["workshopFormulas"]["p"]["costs"] = json!([{"id":"orange","count":1}]);
    assert!(material_recipes(&data, &inv_targets(&[("T4", 20), ("T5", 10)])).is_err());
    data = catalog();
    data["building_data"]["workshopFormulas"]["duplicate"] =
        data["building_data"]["workshopFormulas"]["p"].clone();
    assert!(material_recipes(&data, &inv_targets(&[("T4", 20)])).is_err());
}
#[test]
fn processing_phase_freezes_operator_order_filters_elite_requirements_and_rejects_deer_in_strategy()
{
    use planner_core::config::OrderedStringListMap;
    use planner_planning::copilot::{OperatorRoster, OperatorTraining};
    assert!(
        processing_phase(
            &inv_targets(&[("T4", 20)]),
            &OrderedStringListMap(vec![
                ("甲".into(), vec!["T4".into()]),
                ("九色鹿".into(), vec!["T4".into()]),
            ]),
            None,
            &catalog(),
            &"a".repeat(40),
            &inventory(&[("4001", 1000)]),
            None,
            2,
        )
        .is_err()
    );
    let roster = OperatorRoster(BTreeMap::from([
        (
            "号角".into(),
            OperatorTraining {
                elite: Some(1),
                level: Some(80),
                skill_level: Some(7),
                mastery: vec![],
            },
        ),
        (
            "年".into(),
            OperatorTraining {
                elite: Some(0),
                level: Some(1),
                skill_level: Some(1),
                mastery: vec![],
            },
        ),
    ]));
    // 号角 is only E1 -> skipped for "号角:精二"; 年 is E0 -> included for "年".
    let filtered = processing_phase(
        &inv_targets(&[("T4", 20), ("T5", 10)]),
        &OrderedStringListMap(vec![
            ("号角:精二".into(), vec!["紫料".into()]),
            ("年".into(), vec!["T4".into(), "T5".into()]),
        ]),
        None,
        &catalog(),
        &"a".repeat(40),
        &inventory(&[("4001", 1000)]),
        Some(&roster),
        2,
    )
    .unwrap();
    assert_eq!(
        filtered
            .phase
            .operators
            .iter()
            .map(|o| o.name.as_str())
            .collect::<Vec<_>>(),
        ["年"]
    );
    // Once 号角 reaches E2, "号角:精二" activates in configured order with clean operator name "号角".
    let mut e2_roster = roster;
    e2_roster.0.get_mut("号角").unwrap().elite = Some(2);
    let p = processing_phase(
        &inv_targets(&[("T4", 20), ("T5", 10)]),
        &OrderedStringListMap(vec![
            ("号角:精二".into(), vec!["紫料".into()]),
            ("年".into(), vec!["T5".into()]),
        ]),
        None,
        &catalog(),
        &"a".repeat(40),
        &inventory(&[("4001", 1000)]),
        Some(&e2_roster),
        2,
    )
    .unwrap();
    assert_eq!(
        p.phase
            .operators
            .iter()
            .map(|o| o.name.as_str())
            .collect::<Vec<_>>(),
        ["号角", "年"]
    );
    assert_eq!(
        p.attachments["processing-2-0.json"]["plans"][0]["rooms"]["processing"][0]["operators"][0],
        "号角"
    );
    assert!(p.attachments.contains_key("processing-2-1.json"));
    assert_eq!(
        p.resource_tasks["Planner@Processing2@Home"]["template"][0],
        "SwitchTheme@ToggleSettingsMenu.png"
    );
    assert_eq!(
        p.resource_tasks["Planner@Processing2@Recipe0"]["text"][0],
        "紫料"
    );
    let material = &p.resource_tasks["Planner@Processing2@Material0"];
    assert_eq!(material["baseTask"], "MiniGame@MaterialSynthesis@Material");
    for field in ["roi", "templThreshold", "maskRange"] {
        assert!(material.get(field).is_none(), "{field} must come from Core");
    }
}

#[test]
fn nine_colored_deer_resolves_ordered_padding_recipes_with_hardcoded_skill_buffers_and_inf_skip() {
    use planner_core::config::{
        InventoryConfig, NineColoredDeer, OrderedStringListMap, StockTarget,
    };
    let mut data = catalog();
    data["item_table"]["items"]["purple2"] =
        json!({"name":"紫料二","rarity":"TIER_4","itemType":"MATERIAL"});
    data["item_table"]["items"]["purple_excl"] =
        json!({"name":"聚酸酯块","rarity":"TIER_4","itemType":"MATERIAL"});
    data["item_table"]["items"]["3301"] =
        json!({"name":"技巧概要·卷1","rarity":"TIER_2","itemType":"MATERIAL"});
    data["item_table"]["items"]["3302"] =
        json!({"name":"技巧概要·卷2","rarity":"TIER_3","itemType":"MATERIAL"});
    data["item_table"]["items"]["3303"] =
        json!({"name":"技巧概要·卷3","rarity":"TIER_4","itemType":"MATERIAL"});
    data["item_table"]["items"]["3112"] =
        json!({"name":"碳","rarity":"TIER_2","itemType":"MATERIAL"});
    data["item_table"]["items"]["3113"] =
        json!({"name":"碳素","rarity":"TIER_3","itemType":"MATERIAL"});
    data["item_table"]["items"]["3131"] =
        json!({"name":"基础加固建材","rarity":"TIER_2","itemType":"MATERIAL"});
    data["item_table"]["items"]["3401"] =
        json!({"name":"家具零件","rarity":"TIER_3","itemType":"MATERIAL"});
    data["item_table"]["items"]["30011"] =
        json!({"name":"源岩","rarity":"TIER_1","itemType":"MATERIAL"});
    data["item_table"]["items"]["30012"] =
        json!({"name":"固源岩","rarity":"TIER_2","itemType":"MATERIAL"});
    data["item_table"]["items"]["30013"] =
        json!({"name":"固源岩组","rarity":"TIER_3","itemType":"MATERIAL"});
    data["item_table"]["items"]["30022"] =
        json!({"name":"糖","rarity":"TIER_2","itemType":"MATERIAL"});
    data["item_table"]["items"]["30023"] =
        json!({"name":"糖组","rarity":"TIER_3","itemType":"MATERIAL"});
    data["building_data"]["workshopFormulas"]["p2"] = json!({
        "formulaId":"p2","formulaType":"F_EVOLVE","itemId":"purple2","sortId":2,
        "costs":[{"id":"raw","count":2}],"goldCost":100,"count":1
    });
    data["building_data"]["workshopFormulas"]["pe"] = json!({
        "formulaId":"pe","formulaType":"F_EVOLVE","itemId":"purple_excl","sortId":3,
        "costs":[{"id":"raw","count":2}],"goldCost":100,"count":1
    });
    data["building_data"]["workshopFormulas"]["skill2"] = json!({
        "formulaId":"37","formulaType":"F_SKILL","itemId":"3302","sortId":3001,
        "apCost":360000,"goldCost":0,"count":1,"costs":[{"id":"3301","count":3}]
    });
    data["building_data"]["workshopFormulas"]["skill3"] = json!({
        "formulaId":"38","formulaType":"F_SKILL","itemId":"3303","sortId":3002,
        "apCost":720000,"goldCost":0,"count":1,"costs":[{"id":"3302","count":3}]
    });
    data["building_data"]["workshopFormulas"]["carbon_brick"] = json!({
        "formulaId":"1","formulaType":"F_BUILDING","itemId":"3131","sortId":1001,
        "apCost":360000,"goldCost":800,"count":1,"costs":[{"id":"3112","count":2}]
    });
    data["building_data"]["workshopFormulas"]["carbon_pack"] = json!({
        "formulaId":"4","formulaType":"F_BUILDING","itemId":"3113","sortId":1101,
        "apCost":720000,"goldCost":0,"count":1,"costs":[{"id":"3112","count":3}]
    });
    data["building_data"]["workshopFormulas"]["furn1"] = json!({
        "formulaId":"6","formulaType":"F_BUILDING","itemId":"3401","sortId":1201,
        "apCost":360000,"goldCost":200,"count":4,"costs":[{"id":"3112","count":1}]
    });
    data["building_data"]["workshopFormulas"]["furn2"] = json!({
        "formulaId":"7","formulaType":"F_BUILDING","itemId":"3401","sortId":1202,
        "apCost":720000,"goldCost":200,"count":8,"costs":[{"id":"3113","count":1}]
    });
    data["building_data"]["workshopFormulas"]["rock_t2"] = json!({
        "formulaId":"10","formulaType":"F_EVOLVE","itemId":"30012","sortId":100,
        "apCost":360000,"goldCost":100,"count":1,"costs":[{"id":"30011","count":3}]
    });
    data["building_data"]["workshopFormulas"]["rock_t3"] = json!({
        "formulaId":"11","formulaType":"F_EVOLVE","itemId":"30013","sortId":200,
        "apCost":720000,"goldCost":200,"count":1,"costs":[{"id":"30012","count":5}]
    });
    data["building_data"]["workshopFormulas"]["sugar_t3"] = json!({
        "formulaId":"12","formulaType":"F_EVOLVE","itemId":"30023","sortId":201,
        "apCost":720000,"goldCost":200,"count":1,"costs":[{"id":"30022","count":4}]
    });

    let inv_cfg = InventoryConfig {
        skill_summaries: [80, 50, 100],
        carbons: [50, 50, 50],
        materials: BTreeMap::from([
            ("T1".into(), StockTarget::Count(50)),
            ("T2".into(), StockTarget::Count(100)),
            ("固源岩".into(), StockTarget::Infinity),
            ("T4".into(), StockTarget::Count(20)),
            ("T5".into(), StockTarget::Count(10)),
            ("聚酸酯块".into(), StockTarget::Count(0)),
        ]),
        ..Default::default()
    };
    let deer = NineColoredDeer {
        padding_materials: vec![
            "技巧概要·卷1".into(),
            "技巧概要·卷2".into(),
            "碳".into(),
            "T1".into(),
            "T2".into(),
        ],
    };
    let prepared = processing_phase(
        &inv_cfg,
        &OrderedStringListMap(vec![("年".into(), vec!["T5".into()])]),
        Some(&deer),
        &data,
        &"b".repeat(40),
        &inventory(&[("4001", 1000), ("3301", 105), ("3112", 56)]),
        None,
        0,
    )
    .unwrap();

    // Non-excluded T4 recipes are retained for nine-colored deer; excluded 聚酸酯块 is omitted.
    assert!(prepared.attachments.contains_key("processing-0-deer.json"));
    let plan = prepared.phase.nine_colored_deer.as_ref().unwrap();
    assert_eq!(plan.crit_items, vec!["purple", "purple2"]);
    assert!(
        !prepared
            .phase
            .recipes
            .iter()
            .any(|r| r.item_id == "purple_excl")
    );

    // Even when all non-excluded purple stocks exceed watermark (20), nine-colored deer picks lowest stock (purple2=22 < purple=25).
    let crit = next_crit_recipe(
        &prepared.phase.recipes,
        &plan.crit_items,
        &stocks(&[
            ("4001", 1000),
            ("raw", 10),
            ("purple", 25),
            ("purple2", 22),
            ("purple_excl", 0),
        ]),
    )
    .unwrap();
    assert_eq!(crit.item_id, "purple2");

    // 固源岩 (+inf) is omitted completely from T2 expansion; 糖 (T2=100) and 源岩 (T1=50) remain.
    assert_eq!(
        plan.padding_recipes
            .iter()
            .map(|r| (
                r.ingredient_name.as_str(),
                r.name.as_str(),
                r.min_ingredient_stock
            ))
            .collect::<Vec<_>>(),
        vec![
            ("技巧概要·卷1", "技巧概要·卷2", 80 + 20), // hardcoded +20 buffer
            ("技巧概要·卷2", "技巧概要·卷3", 50 + 50), // hardcoded +50 buffer
            ("碳", "碳素", 50),                        // 0 buffer, zero-LMD preferred
            ("源岩", "固源岩", 50),                    // T1=50, 0 buffer
            ("糖", "糖组", 100),                       // T2=100, 0 buffer (固源岩 skipped!)
        ]
    );
    assert_eq!(plan.padding_recipes[0].tab, WorkshopTab::Skill);
    assert_eq!(plan.padding_recipes[0].mood_cost, 1);
    assert_eq!(plan.padding_recipes[1].tab, WorkshopTab::Skill);
    assert_eq!(plan.padding_recipes[1].mood_cost, 2);
    assert_eq!(plan.padding_recipes[2].tab, WorkshopTab::Building);
    assert_eq!(plan.padding_recipes[2].mood_cost, 2);
    assert_eq!(
        prepared.resource_tasks["Planner@Processing0@PadRecipe0"]["text"][0],
        "技巧概要·卷2"
    );

    // Reserve boundary: 102 with floor 80+20=100 & cost 3 -> 0 crafts; 102 for 卷2 (floor 100) -> 0; falls through to 碳 (56 -> 2 crafts).
    assert_eq!(
        max_padding_crafts(&plan.padding_recipes[0], &stocks(&[("3301", 102)])),
        0
    );
    assert_eq!(
        max_padding_crafts(&plan.padding_recipes[0], &stocks(&[("3301", 103)])),
        1
    );
    let (picked, count) = next_padding_recipe(
        &plan.padding_recipes,
        &stocks(&[("3301", 102), ("3302", 102), ("3112", 56)]),
    )
    .unwrap();
    assert_eq!(picked.item_id, "3113");
    assert_eq!(count, 2);

    // Unknown padding ingredient is rejected.
    let bad = NineColoredDeer {
        padding_materials: vec!["不存在".into()],
    };
    assert!(padding_recipes(&data, &bad, &inv_cfg).is_err());
}

#[test]
fn native_periods_match_inclusively_without_guessing_overlaps() {
    let now = at("2026-11-16T23:00:00+08:00");
    let d = json!({"plans":[{"period":[["22:00","02:00"]]},{"period":[["02:01","21:59"]]}]});
    assert_eq!(select_plan(&d, now, None).unwrap(), 0);
    assert_eq!(select_plan(&d, now, Some(1)).unwrap(), 1);
    assert!(select_plan(&d, now, Some(2)).is_err());
    let d = json!({"plans":[{"period":[["00:00","23:59"]]},{"period":[["00:00","23:59"]]}]});
    assert!(select_plan(&d, now, None).is_err());
}
#[test]
fn frozen_native_parameters_reach_every_attempt_without_modifying_the_schedule() {
    let s = scheme(
        "['infrast', 'recruit']",
        "[infrast]\nfile='base.json'\n[core.StartUp]\nstart_game_enabled=false\n[core.Recruit]\ntimes=0\nfuture_option=true",
    );
    let stored = serde_json::to_vec(&s).unwrap();
    let restored = serde_json::from_slice(&stored).unwrap();
    let mut sources = FrozenSources::default();
    sources
        .insert_json_bytes(s.tasks[0].file.clone().unwrap(), br#"{"plans":[{}]}"#)
        .unwrap();
    let pending = BTreeSet::from(["task:0".to_owned(), "task:1".to_owned()]);
    for selection in [None, Some(&pending)] {
        let p = build_daily_plan(
            &restored,
            1700000000,
            &sources,
            DailyInputs {
                pending: selection,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(p.tasks[0].params["client_type"], "Official");
        assert_eq!(p.tasks[3].params["client_type"], "Official");
        assert_eq!(p.tasks[1].params["filename"], "@file:task-0.json");
        assert_eq!(p.tasks[1].params["mode"], 10000);
        assert_eq!(
            p.core.get("StartUp", "start_game_enabled"),
            Some(&json!(false))
        );
        assert_eq!(p.core.get("Recruit", "times"), Some(&json!(0)));
        assert_eq!(p.core.get("Recruit", "future_option"), Some(&json!(true)));
        assert!(!p.tasks[2].params.contains_key("times"));
        assert!(matches!(p.attachments["task-0.json"], Attachment::Json(_)));
    }
    assert_eq!(serde_json::to_vec(&restored).unwrap(), stored);
}
#[test]
fn retry_only_includes_pending_business_and_keeps_session_parameters() {
    let s = schedule(
        "[session]\nstartup={start_game_enabled=false}\n[[tasks]]\ntype='Award'\n[[tasks]]\ntype='Mall'\n",
    );
    let pending = BTreeSet::from(["task:1".to_string()]);
    let p = build_daily_plan(
        &s,
        1700000000,
        &FrozenSources::default(),
        DailyInputs {
            pending: Some(&pending),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.tasks.len(), 2);
    assert_eq!(p.tasks[0].params["start_game_enabled"], false);
    assert_eq!(p.tasks[1].business_id, "task:1");
}
#[test]
fn expert_fight_requires_real_inventory_then_selects_open_chip_once() {
    let s = schedule(
        "[inventory]\nchips={3261=20}\n[[tasks]]\ntype='Fight'\nstrategy='expert'\npriority=['chips']\nmaterial_stages={}\nfallback_stages=['1-7']\nparams={medicine=0,times=2}\n",
    );
    let a = no_activity();
    assert!(
        build_daily_plan(
            &s,
            at("2026-11-16T12:00:00+08:00"),
            &FrozenSources::default(),
            DailyInputs::default()
        )
        .is_err()
    );
    let inv = inventory(&[("3261", 2)]);
    let p = build_daily_plan(
        &s,
        at("2026-11-16T12:00:00+08:00"),
        &FrozenSources::default(),
        DailyInputs {
            activity: Some(&a),
            inventory: Some(&inv),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.tasks[0].params["stage"], "PR-A-1");
    assert_eq!(p.tasks[0].params["times"], 2);
    assert_eq!(p.tasks[0].params["drops"], json!({"3261": 18}));
    assert!(p.farming_continuations.is_empty());
    assert_eq!(p.farming.len(), 1);
}
#[test]
fn manual_orundum_freezes_six_room_targets_and_requires_fresh_next_base_observation() {
    let mut s = scheme(
        "['infrast']",
        "[infrast]\nfacility_order=['Trade','Mfg','Processing']\n[infrast.plans]\nnormal='n.json'\nthree_gold='g.json'\norundum='o.json'\nsell_only='s.json'\n[infrast.processing]\nstrategy={}",
    );
    s.session = Default::default();
    s.tasks.push(s.tasks[0].clone());
    let observation = InfrastObservation {
        depot: stocks(&[
            ("3003", 1000),
            ("3141", 0),
            ("30012", 241),
            ("4001", 100000),
        ]),
        mode: InfrastMode::Normal,
        recipe: None,
        queued_shards: 0,
        store_ts: 10,
    };
    let mut sources = FrozenSources::default();
    sources.documents.insert(s.tasks[0].files["orundum"].clone(),json!({"plans":[{"rooms":{"manufacture":[{"product":"Originium Shard"},{"product":"Pure Gold"},{"product":"Pure Gold"},{"product":"Battle Record"}],"trading":[{"product":"LMD"},{"product":"Orundum"}]}}]}));
    let p = build_daily_plan(
        &s,
        1700000000,
        &sources,
        DailyInputs {
            observation: Some(&observation),
            manual_entry: Some("intent-1"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.tasks.len(), 1);
    assert_eq!(
        p.tasks[0].params["facility"],
        json!(["Trade", "Mfg", "Processing"])
    );
    assert_eq!(p.orundum.unwrap().targets.len(), 6);
    assert_eq!(p.failures[0].reason, "fresh_observation_required");
    assert!(
        p.evidence_required
            .iter()
            .any(|e| matches!(e, EvidenceRequirement::ProductionApplied { .. }))
    );
    assert_eq!(observation.mode, InfrastMode::Normal);

    s.tasks.truncate(1);
    s.tasks.extend(scheme("['rewards']", "").tasks);
    s.core = serde_json::from_value(json!({"Infrast":{"facility":["Dorm"]}})).unwrap();
    let partial = build_daily_plan(
        &s,
        1700000000,
        &sources,
        DailyInputs {
            observation: Some(&observation),
            manual_entry: Some("intent-1"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(partial.orundum.is_none());
    assert!(partial.diagnostics.iter().any(|d| d.reason.contains("Mfg")));
    assert_eq!(partial.tasks.len(), 1);
    assert_eq!(partial.tasks[0].task_type, "Award");
}
#[test]
fn private_png_freezing_rejects_crc_damage_and_bounded_dimensions() {
    fn chunk(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
        let mut result = (content.len() as u32).to_be_bytes().to_vec();
        result.extend(kind);
        result.extend(content);
        let crc = crc32fast::hash(&result[4..]);
        result.extend(crc.to_be_bytes());
        result
    }
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend(1u32.to_be_bytes());
    header.extend(1u32.to_be_bytes());
    header.extend([8, 6, 0, 0, 0]);
    bytes.extend(chunk(b"IHDR", &header));
    bytes.extend(chunk(b"IDAT", &[]));
    bytes.extend(chunk(b"IEND", &[]));
    assert!(validate_png(&bytes).is_ok());
    let mut bad = bytes.clone();
    bad[20] ^= 1;
    assert!(validate_png(&bad).is_err());
    let mut trailing = bytes;
    trailing.push(0);
    assert!(validate_png(&trailing).is_err());
}
#[test]
fn processing_is_attached_before_its_base_task_after_startup() {
    let s = schedule(
        "[session]\nstartup={}\n[inventory.materials]\nT4=20\nT5=10\n[[tasks]]\ntype='Infrast'\n[tasks.processing]\nstrategy={'甲'=['T4','T5']}\n",
    );
    let inv = inventory(&[("4001", 1000)]);
    let data = catalog();
    let commit = "a".repeat(40);
    let p = build_daily_plan(
        &s,
        1700000000,
        &FrozenSources::default(),
        DailyInputs {
            processing: Some(ProcessingContext {
                catalog: &data,
                catalog_commit: &commit,
                inventory: &inv,
                roster: None,
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.processing[0].before_task, 1);
    assert_eq!(p.tasks[1].task_type, "Infrast");
    assert!(p.attachments.contains_key("processing-0-0.json"));
    assert_eq!(p.processing[0].stock["4001"], 1000);
}
#[test]
fn explicit_chip_target_order_breaks_equal_deficits_across_stages() {
    let s = schedule(
        "[inventory]\nchips={3251=20,3231=20}\n[[tasks]]\ntype='Fight'\nstrategy='expert'\npriority=['chips']\nmaterial_stages={}\nfallback_stages=['1-7']\n",
    );
    let inv = inventory(&[]);
    let a = no_activity();
    let p = build_daily_plan(
        &s,
        at("2026-11-16T12:00:00+08:00"),
        &FrozenSources::default(),
        DailyInputs {
            activity: Some(&a),
            inventory: Some(&inv),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.tasks[0].params["stage"], "PR-B-1");
}

#[test]
fn failed_workshop_preparation_preserves_manual_orundum_intent_and_normal_shift() {
    let s = schedule(
        "[inventory.materials]\nT4=20\n[[tasks]]\ntype='Infrast'\nstrategy='expert'\nparams={facility=['Mfg'],mode=10000}\nprocessing={strategy={'甲'=['T4']}}\nfiles={normal='n.json',three_gold='g.json',orundum='o.json',sell_only='s.json'}\n[[tasks]]\ntype='Award'\n",
    );
    let observation = InfrastObservation {
        depot: stocks(&[
            ("3003", 1000),
            ("3141", 0),
            ("30012", 241),
            ("4001", 100000),
        ]),
        mode: InfrastMode::Normal,
        recipe: None,
        queued_shards: 0,
        store_ts: 10,
    };
    let mut sources = FrozenSources::default();
    sources
        .documents
        .insert(s.tasks[0].files["normal"].clone(), json!({"plans":[{}]}));
    let p = build_daily_plan(
        &s,
        1700000000,
        &sources,
        DailyInputs {
            observation: Some(&observation),
            manual_entry: Some("unconsumed-intent"),
            processing_failure: Some("catalog unavailable"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(p.processing_preparation_failed);
    assert!(p.orundum.is_none());
    assert_eq!(p.decisions[0].mode, InfrastMode::Normal);
    assert_eq!(
        p.tasks
            .iter()
            .map(|t| t.task_type.as_str())
            .collect::<Vec<_>>(),
        ["Infrast", "Award"]
    );
    assert!(
        p.evidence_required
            .iter()
            .all(|e| !matches!(e, EvidenceRequirement::ProductionApplied { .. }))
    );
    assert!(matches!(
        p.businesses[0].state,
        PreparedState::Failed { .. }
    ));
}

#[test]
fn shard_recipe_uses_queue_to_hold_and_free_stock_to_cross_switch_in_thresholds() {
    use ShardRecipe::{Device, Orirock};
    for (current, queued, rock, device, expected) in [
        (Device, 70, 250, 0, Some(Device)),
        (Device, 69, 241, 0, Some(Orirock)),
        (Device, 69, 240, 0, None),
        (Orirock, 70, 0, 121, Some(Orirock)),
        (Orirock, 69, 0, 121, Some(Device)),
        (Orirock, 69, 0, 120, None),
        (Orirock, 69, 2, 121, Some(Orirock)),
        (Device, 70, 140, 0, Some(Device)),
        (Device, 0, 140, 69, None),
    ] {
        let stock = stocks(&[
            ("30012", rock),
            ("30062", device),
            ("4001", 100000),
            ("3141", 101),
        ]);
        let observation = infrast_observation(stock, InfrastMode::Orundum, Some(current), queued);
        let decision = decide_infrast(&observation, &files(), &inventory_policy()).unwrap();
        assert_eq!(decision.recipe, expected);
        assert_eq!(
            decision.mode,
            if expected.is_some() {
                InfrastMode::Orundum
            } else {
                InfrastMode::SellOnly
            }
        );
    }
}

#[test]
fn manual_entry_rejects_insufficient_stock_without_core_and_keeps_independent_award() {
    let schedule = schedule(
        "[[tasks]]\ntype='Infrast'\nstrategy='expert'\nparams={facility=['Mfg'],mode=10000}\nfiles={normal='n.json',three_gold='g.json',orundum='o.json',sell_only='s.json'}\n[[tasks]]\ntype='Award'\n",
    );
    let observation = InfrastObservation {
        depot: stocks(&[("30012", 99), ("30062", 49), ("4001", 100000)]),
        mode: InfrastMode::Normal,
        recipe: None,
        queued_shards: 0,
        store_ts: 1,
    };
    let plan = build_daily_plan(
        &schedule,
        1700000000,
        &FrozenSources::default(),
        DailyInputs {
            observation: Some(&observation),
            manual_entry: Some("rejected-intent"),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(plan.orundum.is_none());
    assert_eq!(plan.tasks.len(), 1);
    assert_eq!(plan.tasks[0].task_type, "Award");
    assert!(
        plan.failures[0].reason.contains(
            "orundum_entry_rejected:rejected-intent:orundum_entry_materials_insufficient"
        )
    );
}

#[test]
fn manual_entry_freezes_device_instruction_when_rock_is_below_reserve() {
    let observation = InfrastObservation {
        depot: stocks(&[("30012", 240), ("30062", 121), ("4001", 100000)]),
        mode: InfrastMode::Normal,
        recipe: None,
        queued_shards: 0,
        store_ts: 1,
    };
    assert_eq!(
        enter_orundum(&observation, "o.json".into(), &inventory_policy())
            .unwrap()
            .recipe,
        Some(ShardRecipe::Device)
    );
    let mut poor = observation;
    poor.depot.insert("4001".into(), 99999);
    assert!(enter_orundum(&poor, "o.json".into(), &inventory_policy()).is_err());
}

#[test]
fn farming_and_garbage_time_share_configured_inventory_goals() {
    use planner_core::config::{InventoryConfig, StockTarget};
    let mut a = no_activity();
    a.side_stories = vec![story(
        "ss",
        300,
        &[
            ("rock", "30012"),
            ("sugar", "30021"),
            ("best", "搓玉效率1.6"),
        ],
    )];
    let mut p = policy();
    p.material_targets = BTreeMap::from([
        ("T1".into(), StockTarget::Count(200)),
        ("T2".into(), StockTarget::Count(200)),
    ]);
    let inv = inventory(&[("30012", 150), ("30021", 200)]);
    let decision = decide_farming(&a, &inv, 100, &p).unwrap();
    assert_eq!(decision.stage, "rock");
    assert_eq!(
        (decision.stock, decision.target, decision.deficit),
        (Some(150), Some(200), Some(50))
    );
    let inv_cfg = InventoryConfig {
        materials: p.material_targets.clone(),
        ..Default::default()
    };
    let goals = planner_planning::shop::garbage_materials(&a.side_stories[0], &inv_cfg, Some(&inv));
    assert_eq!(Some(goals[0].target), decision.target);
    assert_eq!(goals[1].target, 200);
    p.material_targets
        .insert("30012".into(), StockTarget::Count(0));
    assert_eq!(decide_farming(&a, &inv, 100, &p).unwrap().stage, "best");
    p.material_targets = BTreeMap::from([
        ("T1".into(), StockTarget::Count(0)),
        ("T2".into(), StockTarget::Count(0)),
    ]);
    assert_eq!(
        decide_farming(&a, &inventory(&[]), 100, &p).unwrap().stage,
        "best"
    );
}
