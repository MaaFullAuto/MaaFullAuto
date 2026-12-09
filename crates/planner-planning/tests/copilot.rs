use planner_planning::{
    activity::*, annihilation::*, automatic::*, catalog::*, clearance::*, copilot::*, rescue::*,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
fn at(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s).unwrap().timestamp()
}
fn catalog() -> GameCatalog {
    serde_json::from_str(include_str!("fixtures/clearance-catalog.json")).unwrap()
}
fn scripts() -> Vec<Script> {
    serde_json::from_str(include_str!("fixtures/clearance-scripts.json")).unwrap()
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
            stages: vec![],
            minimum_required: None,
        }],
        resource_collection: None,
        mini_games: vec![],
    }
}
fn owned(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| s.to_string()).collect()
}
fn script(id: u64, stage: &str, names: &[&str], mode: i64) -> Script {
    Script {
        id,
        document: json!({"stage_name":stage,"difficulty":mode,"actions":[],"opers":names.iter().map(|n|json!({"name":n,"skill":1})).collect::<Vec<_>>(),"groups":[]}),
    }
}
#[test]
fn weekly_progress_requires_this_cycle_but_old_inventory_time_is_not_aged_out() {
    let now = at("2026-11-18T12:00:00+08:00");
    let (start, end) = week_bounds(now);
    assert_eq!(
        local_time(start).unwrap().to_rfc3339(),
        "2026-11-16T04:00:00+08:00"
    );
    assert_eq!(end - start, 7 * 86400);
    let mut p =
        json!({"status":{"storeTs":start-1},"campaign":{"reward":{"current":1800,"total":1800}}});
    assert!(observe_weekly_progress(&p, now).is_none());
    p["status"]["storeTs"] = json!(start);
    assert!(observe_weekly_progress(&p, now).unwrap().complete());
    assert!(!decide_annihilation(now, &[], observe_weekly_progress(&p, now).as_ref()).run);
    assert!(decide_annihilation(now, &[], None).run);
}
#[test]
fn rotations_require_unique_current_rotating_map() {
    let stages = json!({"stages":{"camp_r_01":{"name":"当前轮换"}}});
    let c = json!({"campaignRotateStageOpenTimes":[{"stageId":"camp_r_01","startTs":1000,"endTs":2999}]});
    assert_eq!(
        current_candidates(&stages, &c, 2000).unwrap()[0].available_until,
        3000
    );
    assert!(current_candidates(&stages, &c, 3000).is_err());
    let c = json!({"campaignRotateStageOpenTimes":[{"stageId":"camp_r_01","startTs":1000,"endTs":2999},{"stageId":"camp_r_02","startTs":1000,"endTs":2999}]});
    assert!(current_candidates(&stages, &c, 2000).is_err());
}
#[test]
fn script_modes_are_explicit_and_do_not_invent_raids() {
    for (v, modes) in [
        (0, vec![false]),
        (1, vec![false]),
        (2, vec![true]),
        (3, vec![false, true]),
    ] {
        assert_eq!(script_modes(&json!({"difficulty":v})).unwrap(), modes);
    }
    for v in [json!(true), Value::Null, json!("3"), json!(-1), json!(4)] {
        assert!(script_modes(&json!({"difficulty":v})).is_err());
    }
    let mut c = catalog();
    c.stage_table["stages"]["act_02"]["hardStagedId"] = Value::Null;
    let defs = stage_definitions(&c.stage_table, None).unwrap();
    assert_eq!(
        targets(&[script(1, "act_02", &[], 3)], &defs)
            .unwrap()
            .len(),
        1
    );
}
#[test]
fn target_order_is_grouped_normal_then_raid_with_dependency_order() {
    let c = catalog();
    let defs = stage_definitions(&c.stage_table, None).unwrap();
    let t = targets(
        &[
            script(2, "act_02", &[], 3),
            script(1, "act_01", &[], 3),
            script(3, "act_01", &[], 1),
        ],
        &defs,
    )
    .unwrap();
    assert_eq!(
        t.iter()
            .map(|t| (t.script_id, t.is_raid))
            .collect::<Vec<_>>(),
        [(1, false), (1, true), (2, false), (2, true)]
    );
    let mut bad = c.stage_table;
    bad["stages"].as_object_mut().unwrap().remove("act_01#f#");
    assert!(stage_definitions(&bad, None).is_err());
}
#[test]
fn target_cycles_and_unknown_stages_are_errors() {
    let mut c = catalog();
    c.stage_table["stages"]["act_01"]["unlockCondition"] =
        json!([{"stageId":"act_02","completeState":"PASS"}]);
    let d = stage_definitions(&c.stage_table, None).unwrap();
    assert!(targets(&scripts(), &d).is_err());
    assert!(targets(&[script(99, "unknown", &[], 1)], &d).is_err());
}
#[test]
fn ownership_does_not_use_global_name_map_as_roster() {
    let p = json!({"charInfoMap":{"a":{"id":"a","name":"甲"},"b":{"id":"b","name":"乙"},"c":{"id":"char_1001_amiya2","name":"阿米娅"}}});
    assert_eq!(
        observe_operators(
            &json!({"characters":[{"id":"a"},{"id":"char_1001_amiya2"}]}),
            &p
        )
        .unwrap(),
        owned(&["甲", "阿米娅(近卫)"])
    );
    assert!(observe_operators(&json!({"characters":[{"id":"unknown"}]}), &p).is_err());
    assert!(observe_operators(&json!({}), &p).is_err());
}
#[test]
fn bipartite_group_matching_reassigns_without_duplicate_operators() {
    let s = json!({"opers":[],"groups":[{"name":"g1","opers":[{"name":"甲"},{"name":"乙"}]},{"name":"g2","opers":[{"name":"甲"}]}],"actions":[{"name":"g1"}]});
    let f = resolve_formation(&s, &owned(&["甲", "乙"]), 0).unwrap();
    assert_eq!(f.document["groups"][0]["opers"][0]["name"], "乙");
    let f = resolve_formation(&s, &owned(&["甲"]), 1).unwrap();
    assert_eq!(f.missing, ["乙"]);
    assert_eq!(f.document["actions"], s["actions"]);
    assert!(
        resolve_formation(
            &json!({"opers":[{"name":"甲"},{"name":"甲"}]}),
            &owned(&["甲"]),
            1
        )
        .is_err()
    );
}
#[test]
fn one_placement_union_keeps_per_battle_skill_usage_and_merges_requirements() {
    let mut a = script(1, "act_01", &["甲"], 3);
    a.document["opers"][0]["skill_usage"] = json!(1);
    a.document["opers"][0]["requirements"] = json!({"elite":1,"level":80,"module":-1});
    let mut b = script(2, "act_02", &["乙"], 3);
    b.document["groups"] = json!([{"name":"alias","opers":[{"name":"甲","skill":1,"skill_usage":2,"requirements":{"elite":2,"level":60,"module":1}}]}]);
    let FormationReuse::Ready(fixed) =
        shared_formation(&[a.clone(), b], &owned(&["甲", "乙"])).unwrap()
    else {
        panic!()
    };
    assert_eq!(fixed[&1]["opers"][0]["skill_usage"], 1);
    assert_eq!(fixed[&2]["groups"][0]["opers"][0]["skill_usage"], 2);
    assert_eq!(fixed[&1]["opers"][0]["requirements"]["elite"], 2);
    assert!(fixed[&1]["opers"][1].get("skill_usage").is_none());
    assert_eq!(a.document["opers"][0]["requirements"]["elite"], 1);
}
#[test]
fn one_placement_conflicts_disable_reuse() {
    let a = script(1, "act_01", &["甲"], 3);
    let mut b = script(2, "act_02", &["甲"], 3);
    b.document["opers"][0]["skill"] = json!(2);
    assert!(matches!(
        shared_formation(&[a, b], &owned(&["甲"])).unwrap(),
        FormationReuse::Unavailable("formation_conflict")
    ));
}
#[test]
fn collection_pagination_checks_creator_duplicates_and_completeness() {
    let mut source = CopilotSnapshot {
        set_pages: vec![
            json!({"data":[{"id":1,"name":"活动","creator_id":"7661"}],"has_next":true}),
        ],
        ..Default::default()
    };
    assert!(source.collections(&mut Budget::default()).is_err());
    source.set_pages.push(json!({"data":[],"has_next":false}));
    assert_eq!(source.collections(&mut Budget::default()).unwrap().len(), 1);
    source.set_pages[1] =
        json!({"data":[{"id":1,"name":"活动","creator_id":"7661"}],"has_next":false});
    assert!(source.collections(&mut Budget::default()).is_err());
}
#[test]
fn clearance_freezes_original_scripts_and_maps_current_activity_with_catalog_commit() {
    let c = catalog();
    let p = prepare_clearance(&scripts(), &c, &activity(), 2000, None).unwrap();
    assert_eq!(p.plan.catalog_commit, "a".repeat(40));
    assert_eq!(p.plan.required.len(), 4);
    assert_eq!(p.attachments.len(), 2);
    assert_eq!(p.plan.targets.len(), 4);
    assert_eq!(
        p.resource_tasks["Planner@Clearance0@TerminalReady"]["template"],
        "StageResource.png"
    );
    assert_eq!(
        p.resource_tasks["Planner@Clearance0@Region"],
        json!({
            "baseTask": "SS-OpenOcr",
            "text": ["区域"],
            "roi": [0, 0, 1280, 720],
            "next": ["Planner@Clearance0@Map", "Planner@Clearance0@Locked"],
        })
    );
    assert_eq!(
        p.resource_tasks["Planner@Clearance0@NonPerfect"]["template"],
        "StageDrops-Stars-2.png"
    );
}
#[test]
fn scope_does_not_treat_missing_future_region_metadata_as_full_activity() {
    let mut c = catalog();
    c.activity_table["zoneToActivity"]["future"] = json!("event");
    let s = activity_scope(&c, "event", None).unwrap();
    assert!(!s.catalog_complete);
    assert_eq!(s.zones.len(), 2);
    let r = activity_regions(&activity(), &c, 2000).unwrap();
    assert!(!r[0].regions_known);
    assert_eq!(
        r[0].regions
            .iter()
            .find(|r| r.zone_id == "future")
            .unwrap()
            .status,
        "unknown"
    );
}
#[test]
fn intermediate_plots_are_transparent_but_tail_plots_and_tutorials_block() {
    let mut c = catalog();
    let base = c.stage_table["stages"]["act_01"].clone();
    for (id, code, story, parent) in [
        ("plot", "EV-ST-1", true, "act_01"),
        ("tutorial", "EV-TR-1", false, "plot"),
        ("tail", "EV-ST-2", true, "tutorial"),
    ] {
        let mut s = base.clone();
        s["stageId"] = json!(id);
        s["code"] = json!(code);
        s["hardStagedId"] = Value::Null;
        s["isStoryOnly"] = json!(story);
        s["unlockCondition"] = json!([{"stageId":parent,"completeState":"PASS"}]);
        c.stage_table["stages"][id] = s;
    }
    c.stage_table["stages"]["act_02"]["unlockCondition"] =
        json!([{"stageId":"tail","completeState":"PASS"}]);
    c.activity_table["zoneToActivity"]["zone2"] = json!("event");
    c.zone_table["zones"]["zone2"] = json!({"zoneNameSecond":"后续区域"});
    c.zone_table["zoneValidInfo"]["zone2"] = json!({"startTs":1000,"endTs":2999});
    for id in ["act_02", "act_02#f#"] {
        c.stage_table["stages"][id]["zoneId"] = json!("zone2");
    }
    let scope = activity_scope(&c, "event", Some(2000)).unwrap();
    assert!(!scope.required.contains(&("plot".into(), false)));
    assert!(scope.required.contains(&("tail".into(), false)));
    let mut p = prepare_clearance(&scripts(), &c, &activity(), 2000, None).unwrap();
    add_tutorial_barriers(&mut p, &c, 2000).unwrap();
    let ids: Vec<_> = p
        .plan
        .targets
        .iter()
        .map(|t| t.target.game_stage_id.as_str())
        .collect();
    let tr = ids.iter().position(|s| *s == "tutorial").unwrap();
    let tail = ids.iter().position(|s| *s == "tail").unwrap();
    let battle = ids.iter().position(|s| *s == "act_02").unwrap();
    assert!(tr < tail && tail < battle);
    assert!(matches!(
        p.plan.targets[tr].kind,
        TargetKind::MissingTutorial
    ));
    assert!(
        p.plan.targets[tail]
            .prerequisites
            .contains(&("tutorial".into(), false))
    );
}
fn search_fixture() -> (GameCatalog, CopilotSnapshot, Vec<Collection>) {
    let mut c = catalog();
    for id in ["act_01", "act_01#f#"] {
        c.stage_table["stages"][id]["code"] = json!("EV-1");
    }
    let rows = vec![
        Collection {
            id: 30,
            name: "EV EX一摆到底".into(),
            creator_id: "7661".into(),
        },
        Collection {
            id: 20,
            name: "EV 普通一摆到底".into(),
            creator_id: "7661".into(),
        },
        Collection {
            id: 40,
            name: "EV 普通全关卡".into(),
            creator_id: "7661".into(),
        },
    ];
    let source = CopilotSnapshot {
        sets: BTreeMap::from([
            (30, json!({"copilot_ids":[3]})),
            (20, json!({"copilot_ids":[2]})),
            (40, json!({"copilot_ids":[4]})),
        ]),
        scripts: BTreeMap::from([
            (3, script(3, "act_02", &["甲", "乙"], 3).document),
            (2, script(2, "act_01", &["乙"], 3).document),
            (4, script(4, "act_01", &["甲"], 3).document),
        ]),
        ..Default::default()
    };
    (c, source, rows)
}
#[test]
fn normal_activity_opens_only_collections_needed_by_pending_regions() {
    use planner_planning::automatic::{CollectionSource, prepare_automatic_from};
    struct Trace {
        snapshot: CopilotSnapshot,
        rows: Vec<Collection>,
        ids: BTreeSet<u64>,
        index_reads: usize,
    }
    impl CollectionSource for Trace {
        type Error = planner_planning::Error;
        fn collections(&mut self) -> planner_planning::Result<Vec<Collection>> {
            self.index_reads += 1;
            Ok(self.rows.clone())
        }
        fn ensure_set(&mut self, id: u64) -> planner_planning::Result<&CopilotSnapshot> {
            self.ids.insert(id);
            Ok(&self.snapshot)
        }
        fn standalone(
            &mut self,
            _: &StageKey,
            _: &dyn OperatorEligibility,
        ) -> planner_planning::Result<Option<Script>> {
            panic!("a complete collection must not trigger a single-script lookup")
        }
    }
    let (catalog, snapshot, rows) = search_fixture();
    let mut source = Trace {
        snapshot,
        rows,
        ids: BTreeSet::new(),
        index_reads: 0,
    };
    let roster = owned(&["甲", "乙"]);
    let plan = prepare_automatic_from(
        &mut source,
        &catalog,
        &activity(),
        &roster,
        &BTreeMap::new(),
        2000,
    )
    .unwrap()
    .plan;
    assert_eq!(source.index_reads, 1);
    assert_eq!(source.ids, BTreeSet::from([20, 30]));
    source.ids.clear();
    let done = BTreeMap::from([(plan.activity_id, plan.required.into_iter().collect())]);
    prepare_automatic_from(&mut source, &catalog, &activity(), &roster, &done, 2000).unwrap();
    assert_eq!(source.index_reads, 1);
    assert!(source.ids.is_empty());
}

#[test]
fn automatic_search_uses_single_scripts_and_retains_only_reachable_progress() {
    let mut c = catalog();
    for (id, code) in [("act_01", "EV-1"), ("act_02", "EV-2")] {
        c.stage_table["stages"][id]["code"] = json!(code);
        c.stage_table["stages"][format!("{id}#f#")]["code"] = json!(code);
    }
    let mut source = CopilotSnapshot {
        standalone: [(("act_02".into(), false), script(3, "act_02", &["甲"], 3))].into(),
        ..Default::default()
    };
    let roster = owned(&["甲"]);
    let stages = |plan: &PreparedClearance| {
        plan.plan
            .targets
            .iter()
            .filter(|t| matches!(t.kind, TargetKind::Battle))
            .map(|t| {
                (
                    t.target.stage_id.clone(),
                    t.target.is_raid,
                    t.target.script_id,
                )
            })
            .collect::<Vec<_>>()
    };
    let blocked = select_sets(
        &source,
        &activity(),
        &c,
        &roster,
        &BTreeSet::new(),
        &[],
        2000,
        None,
    )
    .unwrap();
    assert!(stages(&blocked).is_empty());
    assert!(blocked.attachments.is_empty());

    let partial = Collection {
        id: 10,
        name: "EV 普通".into(),
        creator_id: CREATOR_ID.into(),
    };
    source.sets.insert(10, json!({"copilot_ids":[2]}));
    source
        .scripts
        .insert(2, script(2, "act_01", &["甲"], 1).document);
    let plan = select_sets(
        &source,
        &activity(),
        &c,
        &roster,
        &BTreeSet::new(),
        &[partial],
        2000,
        None,
    )
    .unwrap();
    assert_eq!(
        stages(&plan),
        [
            ("act_01".into(), false, 2),
            ("act_02".into(), false, 3),
            ("act_02".into(), true, 3)
        ]
    );
    assert_eq!(plan.plan.selection[0].status, "individual_scripts");
    assert!(
        plan.plan
            .targets
            .iter()
            .all(|t| t.formation_group.is_none())
    );

    let completed = BTreeSet::from([
        ("act_01".into(), false),
        ("act_01".into(), true),
        ("old_raid_removed_from_catalog".into(), true),
    ]);
    let resumed = select_sets(
        &source,
        &activity(),
        &c,
        &roster,
        &completed,
        &[],
        2000,
        None,
    )
    .unwrap();
    assert_eq!(
        stages(&resumed),
        [("act_02".into(), false, 3), ("act_02".into(), true, 3)]
    );
    assert_eq!(resumed.plan.completed, completed);
}

#[test]
fn advanced_regions_wait_for_collection_and_require_raid_coverage() {
    let (mut catalog, mut source, rows) = search_fixture();
    source.scripts.get_mut(&3).unwrap()["difficulty"] = json!(1);
    source
        .standalone
        .insert(("act_02".into(), true), script(9, "act_02", &["甲"], 2));
    let completed = BTreeSet::from([("act_01".into(), false), ("act_01".into(), true)]);
    let prepare = |source: &CopilotSnapshot, catalog: &GameCatalog| {
        select_sets(
            source,
            &activity(),
            catalog,
            &owned(&["甲", "乙"]),
            &completed,
            &rows,
            2000,
            None,
        )
        .unwrap()
    };

    let pending = prepare(&source, &catalog);
    assert!(pending.plan.targets.is_empty());
    assert_eq!(pending.plan.selection[0].status, "no_usable_set");
    assert_eq!(
        pending
            .plan
            .missing_copilots
            .iter()
            .map(|job| job.stage.clone())
            .collect::<Vec<_>>(),
        [("act_02".into(), false), ("act_02".into(), true)]
    );

    source.scripts.get_mut(&3).unwrap()["difficulty"] = json!(3);
    let ready = prepare(&source, &catalog);
    assert_eq!(ready.plan.selection[0].set_id, Some(30));
    assert!(ready.plan.missing_copilots.is_empty());
    assert_eq!(
        ready
            .plan
            .targets
            .iter()
            .map(|target| target.target.is_raid)
            .collect::<Vec<_>>(),
        [false, true]
    );

    catalog.stage_table["stageValidInfo"]["act_02"]["startTs"] = json!(2100);
    let future = prepare(&source, &catalog);
    assert!(future.plan.targets.is_empty());
    assert!(future.plan.missing_copilots.is_empty());
    assert!(future.plan.selection.is_empty());
}

#[test]
fn complete_normal_collection_can_get_the_missing_tutorial_from_a_single_job() {
    let (mut catalog, mut source, rows) = search_fixture();
    let stages = &mut catalog.stage_table["stages"];
    stages["tutorial"] = json!({
        "stageId":"tutorial","levelId":"activities/act/level_tutorial",
        "code":"EV-TR-1","zoneId":"zone","difficulty":"NORMAL","hardStagedId":null,
        "unlockCondition":[]
    });
    stages["act_01"]["unlockCondition"] =
        json!([{"stageId":"tutorial","completeState":"COMPLETE"}]);
    let roster = owned(&["甲"]);
    let completed = BTreeSet::new();
    let blocked = select_sets(
        &source,
        &activity(),
        &catalog,
        &roster,
        &completed,
        &rows,
        2000,
        None,
    )
    .unwrap();
    assert!(
        blocked
            .plan
            .missing_copilots
            .iter()
            .any(|job| job.code == "EV-TR-1")
    );
    assert!(
        blocked
            .plan
            .targets
            .iter()
            .all(|target| !matches!(target.kind, TargetKind::Battle))
    );

    source
        .standalone
        .insert(("tutorial".into(), false), script(8, "tutorial", &[], 1));
    let prepared = select_sets(
        &source,
        &activity(),
        &catalog,
        &roster,
        &completed,
        &rows,
        2000,
        None,
    )
    .unwrap();
    assert_eq!(prepared.plan.selection[0].set_id, Some(40));
    assert_eq!(prepared.plan.targets[0].target.code, "EV-TR-1");
    assert!(
        prepared
            .plan
            .missing_copilots
            .iter()
            .all(|job| job.region != "normal")
    );
}
#[test]
fn automatic_search_requires_owned_formation_for_normal_ex_and_raid() {
    let (c, s, rows) = search_fixture();
    let p = select_sets(
        &s,
        &activity(),
        &c,
        &owned(&["甲"]),
        &BTreeSet::new(),
        &rows,
        2000,
        None,
    )
    .unwrap();
    assert_eq!(
        p.plan
            .selection
            .iter()
            .map(|d| (d.region.as_str(), d.set_id))
            .collect::<Vec<_>>(),
        [("normal", Some(40)), ("EX", None)]
    );
    assert!(
        p.plan
            .targets
            .iter()
            .filter(|t| t.target.code == "EV-1")
            .all(|t| t.target.script_id == 4)
    );
    assert!(
        !p.plan
            .targets
            .iter()
            .any(|t| t.target.code.contains("EX") && matches!(t.kind, TargetKind::Battle))
    );
    let p = select_sets(
        &s,
        &activity(),
        &c,
        &owned(&["甲", "乙"]),
        &BTreeSet::new(),
        &rows,
        2000,
        None,
    )
    .unwrap();
    assert_eq!(p.plan.selection[0].set_id, Some(20));
}
#[test]
fn completed_full_battles_skip_collection_download_and_do_not_execute_again_implicitly() {
    let c = catalog();
    let all = activity_scope(&c, "event", Some(2000))
        .unwrap()
        .required
        .into_iter()
        .collect();
    let p = prepare_automatic(
        &CopilotSnapshot::default(),
        &c,
        &activity(),
        &BTreeSet::new(),
        &BTreeMap::from([("event".into(), all)]),
        2000,
    )
    .unwrap();
    assert!(p.plan.targets.is_empty());
    assert!(p.plan.catalog_complete);
}
fn context() -> RescueContext {
    RescueContext {
        candidate: RotationCandidate {
            stage_id: "camp_r_01".into(),
            name: "当前轮换".into(),
            available_from: 1000,
            available_until: 3000,
        },
        catalog_commit: "a".repeat(40),
        prepared_at: 1500,
        owned_operators: owned(&["甲"]),
        operator_roster: None,
    }
}
fn proof() -> NoProxyEvidence {
    NoProxyEvidence {
        requested_stage: "Annihilation".into(),
        game_stage_id: "camp_r_01".into(),
        recognized_name: "当前轮换".into(),
        no_proxy: true,
        observed_at: 1990,
        references: vec!["live-no-proxy".into(), "live-map".into()],
    }
}
#[test]
fn no_proxy_rescue_requires_live_evidence_then_selects_owned_only_script() {
    let s = CopilotSnapshot {
        annihilation_pages: vec![
            json!({"data":[{"id":1,"uploader_id":7661,"available":true,"content":"{\"stage_name\":\"camp_r_01\"}"},{"id":2,"uploader_id":"7661","available":true,"content":"{\"stage_name\":\"camp_r_01\"}"}],"has_next":false}),
        ],
        scripts: BTreeMap::from([
            (1, script(1, "camp_r_01", &["乙"], 1).document),
            (2, script(2, "camp_r_01", &["甲"], 1).document),
        ]),
        ..Default::default()
    };
    let p = prepare_rescue(&s, &context(), &proof(), 2000).unwrap();
    assert_eq!(p.script_id, 2);
    assert_eq!(p.rejected.len(), 1);
    assert!(p.copilot_params.get("support_unit_usage").is_none());
    assert!(p.copilot_params.get("use_sanity_potion").is_none());
    assert_eq!(
        p.copilot_params["filename"],
        format!("@file:{}", p.filename)
    );
    assert!(p.copilot_params.get("copilot_list").is_none());
    let mut bad = proof();
    bad.no_proxy = false;
    assert!(prepare_rescue(&s, &context(), &bad, 2000).is_err());
    assert!(prepare_rescue(&s, &context(), &proof(), 3000).is_err());
}
#[test]
fn chain_completed_alone_never_certifies_annihilation_rescue() {
    let mut v = RescueVerification {
        settlement_reference: None,
        delegation_ready_reference: None,
        delegation_after_settlement: false,
        map_stage_ids: vec!["camp_r_01".into()],
        observed_at: 2000,
        copilot_chain_completed: true,
        verification_chain_completed: true,
    };
    assert!(!verify_rescue(&context(), &v).unwrap());
    v.settlement_reference = Some("settled".into());
    v.delegation_ready_reference = Some("ready".into());
    v.delegation_after_settlement = true;
    assert!(verify_rescue(&context(), &v).unwrap());
    v.map_stage_ids = vec!["other".into()];
    assert!(!verify_rescue(&context(), &v).unwrap());
}

#[test]
fn one_placement_union_includes_already_completed_collection_members() {
    let (mut c, mut source, rows) = search_fixture();
    for id in ["act_01", "act_01#f#"] {
        c.stage_table["stages"][id]["code"] = json!("EV-EX-1");
    }
    source.sets.insert(30, json!({"copilot_ids":[2,3]}));
    source
        .scripts
        .insert(2, script(2, "act_01", &["甲"], 3).document);
    source
        .scripts
        .insert(3, script(3, "act_02", &["乙"], 3).document);
    let completed = BTreeSet::from([("act_01".into(), false), ("act_01".into(), true)]);
    let p = select_sets(
        &source,
        &activity(),
        &c,
        &owned(&["甲", "乙"]),
        &completed,
        &rows[..1],
        2000,
        None,
    )
    .unwrap();
    let roster: BTreeSet<_> = p.attachments["clearance-3.json"]["opers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["name"].as_str().unwrap())
        .collect();
    assert_eq!(roster, BTreeSet::from(["甲", "乙"]));
    assert!(
        p.plan
            .targets
            .iter()
            .all(|t| t.formation_group.as_deref() == Some("set-30"))
    );
}
#[test]
fn api_envelope_failure_is_not_a_valid_search_snapshot() {
    assert_eq!(
        decode_api_response(br#"{"status_code":200,"data":{"has_next":false,"data":[]}}"#).unwrap()
            ["has_next"],
        false
    );
    assert!(
        decode_api_response(br#"{"status_code":500,"data":{"has_next":false,"data":[]}}"#).is_err()
    );
    assert!(decode_api_response(b"not JSON").is_err());
}

#[test]
fn unknown_raids_are_observable_without_a_usable_copilot_set() {
    let c = catalog();
    let mut p = prepare_clearance(&[], &c, &activity(), 2000, Some("event")).unwrap();
    p.plan.completed = p.plan.required.iter().filter(|k| !k.1).cloned().collect();
    add_raid_probes(&mut p, &c).unwrap();
    assert!(!p.plan.targets.is_empty());
    assert!(p.plan.targets.iter().all(|t| t.target.is_raid
        && matches!(t.kind, TargetKind::RaidProbe)
        && t.filename.is_none()));
    assert!(p.plan.targets.iter().all(|t| {
        p.resource_tasks
            .contains_key(&format!("{}@Map", t.navigation))
    }));
    let count = p.plan.targets.len();
    add_raid_probes(&mut p, &c).unwrap();
    assert_eq!(p.plan.targets.len(), count);
    p.plan.completed = p.plan.required.iter().cloned().collect();
    p.plan.targets.clear();
    add_raid_probes(&mut p, &c).unwrap();
    assert!(p.plan.targets.is_empty());
}

fn training_roster() -> OperatorRoster {
    observe_operator_roster(
        &json!({"characters":[
            {"id":"a","evolvePhase":2,"level":1,"mainSkillLevel":7,"skills":[{"level":3},{"level":1},{"level":0}],"equips":[]},
            {"id":"b","evolvePhase":1,"level":80,"mainSkillLevel":7,"skills":[{"level":0},{"level":0}]},
            {"id":"c","evolvePhase":2,"level":1,"mainSkillLevel":1,"skills":[{"level":0},{"level":0},{"level":0}]}
        ]}),
        &json!({"charInfoMap":{"a":{"id":"a","name":"甲"},"b":{"id":"b","name":"乙"},"c":{"id":"c","name":"冻河"}}}),
    ).unwrap()
}
#[test]
fn automatic_eligibility_checks_elite_and_selected_skill_but_ignores_level_module_potential() {
    let roster = training_roster();
    assert!(roster.can_use(&json!({"name":"甲","skill":1,"requirements":{"elite":2,"level":90,"skill_level":10,"module":3,"potentiality":6}})));
    assert!(
        roster.can_use(&json!({"name":"甲","skill":2,"requirements":{"elite":2,"skill_level":10}}))
    );
    assert!(
        roster.can_use(&json!({"name":"甲","skill":2,"requirements":{"elite":2,"skill_level":8}}))
    );
    assert!(
        !roster.can_use(&json!({"name":"乙","skill":2,"requirements":{"elite":2,"skill_level":7}}))
    );
    assert!(!roster.can_use(&json!({"name":"乙","skill":3})));
    assert!(
        !roster
            .can_use(&json!({"name":"冻河","skill":2,"requirements":{"elite":2,"skill_level":10}}))
    );
    assert!(!roster.can_use(&json!({"name":"未持有","skill":1})));
    assert!(!roster.can_use(&json!({"name":"甲","requirements":{"skill_level":11}})));
}
#[test]
fn automatic_formation_uses_qualified_group_alternative_without_support() {
    let roster = training_roster();
    let script = json!({"opers":[],"groups":[{"name":"输出","opers":[
        {"name":"冻河","skill":2,"requirements":{"skill_level":10}},
        {"name":"甲","skill":1,"requirements":{"skill_level":10,"level":90,"module":3}}
    ]}]});
    let chosen = resolve_formation(&script, &roster, 0).unwrap();
    assert!(chosen.missing.is_empty());
    assert_eq!(chosen.document["groups"][0]["opers"][0]["name"], "甲");
    let unavailable =
        json!({"opers":[{"name":"冻河","skill":2,"requirements":{"elite":2,"skill_level":10}}]});
    assert!(resolve_formation(&unavailable, &roster, 0).is_err());
}
#[test]
fn unknown_training_is_not_assumed_to_meet_a_required_skill() {
    let roster = OperatorRoster(BTreeMap::from([(
        "甲".into(),
        OperatorTraining {
            elite: Some(2),
            level: None,
            skill_level: None,
            mastery: vec![],
        },
    )]));
    assert!(!roster.can_use(&json!({"name":"甲","skill":1,"requirements":{"skill_level":7}})));
}

#[test]
fn automatic_search_rejects_untrained_set_and_chooses_qualified_fallback() {
    let (catalog, mut source, rows) = search_fixture();
    source.scripts.get_mut(&2).unwrap()["opers"][0]["requirements"] =
        json!({"elite":2,"skill_level":7});
    source.scripts.get_mut(&3).unwrap()["opers"][1]["requirements"] =
        json!({"elite":2,"skill_level":7});
    source.scripts.get_mut(&4).unwrap()["opers"][0]["requirements"] =
        json!({"elite":2,"skill_level":10,"level":90,"module":9});
    let prepared = select_sets(
        &source,
        &activity(),
        &catalog,
        &training_roster(),
        &BTreeSet::new(),
        &rows,
        2000,
        None,
    )
    .unwrap();
    assert_eq!(prepared.plan.selection[0].set_id, Some(40));
    assert_eq!(prepared.plan.selection[1].set_id, None);
    let target = &prepared.plan.targets[0];
    let mut frozen = serde_json::to_value(target).unwrap();
    assert!(frozen.get("support_unit_usage").is_none());
    serde_json::from_value::<planner_planning::clearance::ClearanceTarget>(frozen.clone()).unwrap();
    frozen["support_unit_usage"] = 1.into();
    assert!(
        serde_json::from_value::<planner_planning::clearance::ClearanceTarget>(frozen).is_err()
    );
}

#[test]
fn automatic_skill_requirement_caps_at_seven_and_never_checks_mastery() {
    for base in 1..=7 {
        let roster = OperatorRoster(BTreeMap::from([(
            "甲".into(),
            OperatorTraining {
                elite: Some(2),
                level: None,
                skill_level: Some(base),
                mastery: vec![],
            },
        )]));
        for required in 1..=10 {
            assert_eq!(roster.can_use(&json!({"name":"甲","skill":2,"requirements":{"elite":2,"skill_level":required}})),base>=required.min(7),"base={base}, required={required}");
        }
        assert!(
            roster.can_use(
                &json!({"name":"甲","skill":2,"requirements":{"elite":-1,"skill_level":-1}})
            )
        );
    }
}

#[test]
fn rerun_targets_include_tenth_normal_stage_and_use_native_stage_navigation() {
    let mut c = catalog();
    for (id, code) in [("normal01", "EV-1"), ("normal10", "EV-10")] {
        c.stage_table["stages"][id] = json!({"stageId":id,"zoneId":"zone","code":code,"difficulty":"NORMAL","hardStagedId":null});
    }
    c.stage_table["stages"]["act_02"]["code"] = json!("EV-EX-8");
    let a = activity();
    let p = prepare_reopen(
        &c,
        &a.side_stories[0],
        "event",
        &BTreeSet::new(),
        &BTreeSet::new(),
        2000,
    )
    .unwrap();
    assert!(
        p.plan
            .targets
            .iter()
            .any(|t| t.target.code == "EV-10" && !t.target.is_raid)
    );
    assert!(
        p.plan
            .targets
            .iter()
            .any(|t| t.target.code == "EV-EX-8" && t.target.is_raid)
    );
    for t in p.plan.targets.iter().filter(|t| !t.target.is_raid) {
        let n = |s| format!("{}@{s}", t.navigation);
        assert_eq!(
            p.resource_tasks[&n("ClickStageName")]["text"],
            json!([t.target.code])
        );
        assert!(
            p.resource_tasks[&n("ClickedCorrectStage")]["next"]
                .as_array()
                .unwrap()
                .contains(&json!("StageQueue@CheckPrts"))
        );
        assert_eq!(
            p.resource_tasks[&n("NoProxy")]["template"],
            "UnableToAgent.png"
        );
        assert_eq!(
            p.resource_tasks[&n("NoProxyAlt")]["template"],
            "UnableToAgent2.png"
        );
    }
}
#[test]
fn story_returns_to_map_after_the_native_plot_chain() {
    let nodes = story_nodes("Planner@Story0", "EV-ST-4");
    assert_eq!(
        nodes["Planner@Story0@PlotPanel"]["sub"],
        json!(["BattleStartPlot"])
    );
    assert_eq!(
        nodes["Planner@Story0@PlotPanel"]["next"],
        json!(["Planner@Story0@PlotReturned"])
    );
}
#[test]
fn rerun_execution_progress_is_separate_from_skland_and_prior_activity_windows() {
    use planner_planning::progress::{ReopenCompletion, apply_reopen_runs};
    let mut c = catalog();
    c.activity_table["basicInfo"]["event"]["isReplicate"] = json!(true);
    c.stage_table["stages"]["normal10"] = json!({"stageId":"normal10","zoneId":"zone","code":"EV-10","difficulty":"NORMAL","hardStagedId":null});
    c.stage_table["stages"]["act_02"]["code"] = json!("EV-EX-8");
    let mut a = activity();
    a.side_stories[0].key = "SSReopen".into();
    let mut known = BTreeMap::from([(
        "event".into(),
        BTreeSet::from([("normal10".into(), false), ("act_02".into(), true)]),
    )]);
    apply_reopen_runs(&mut known, &c, &a, &[], 2000).unwrap();
    assert!(
        known["event"].is_empty(),
        "historical completion is not a repeat victory"
    );
    let run = ReopenCompletion {
        activity_id: "event".into(),
        stage_id: "normal10".into(),
        is_raid: false,
        available_from: 1000,
        available_until: 3000,
    };
    let mut old = run.clone();
    old.available_from = 1;
    apply_reopen_runs(&mut known, &c, &a, &[old], 2000).unwrap();
    assert!(known["event"].is_empty());
    apply_reopen_runs(&mut known, &c, &a, &[run], 2000).unwrap();
    assert_eq!(known["event"], BTreeSet::from([("normal10".into(), false)]));
    let p = prepare_reopen(
        &c,
        &a.side_stories[0],
        "event",
        &known["event"],
        &BTreeSet::new(),
        2000,
    )
    .unwrap();
    assert!(!p.plan.targets.iter().any(|t| t.target.code == "EV-10"));
    assert!(p.plan.targets.iter().any(|t| t.target.code == "EV-EX-8"));
}
