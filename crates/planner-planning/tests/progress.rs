use planner_planning::{activity::ActivityData, catalog::GameCatalog, progress};
use serde_json::{Value, json};
use std::collections::BTreeMap;
fn catalog() -> GameCatalog {
    let mut stages = serde_json::Map::new();
    for (id, code, zone) in [
        ("battle", "TL-1", "normal"),
        ("story", "TL-ST-1", "normal"),
        ("tutorial", "TL-TR-1", "normal"),
        ("ex", "TL-EX-1", "ex"),
        ("s", "TL-S-1", "s"),
    ] {
        stages.insert(
            id.into(),
            json!({"stageId":id,"code":code,"zoneId":zone,"difficulty":"NORMAL"}),
        );
    }
    stages.insert(
        "raid".into(),
        json!({"stageId":"raid","code":"TL-EX-1","zoneId":"ex","difficulty":"FOUR_STAR"}),
    );
    serde_json::from_value(json!({"commit":"a".repeat(40),"stage_table":{"stages":stages},"zone_table":{"zones":{}},"activity_table":{"basicInfo":{"event":{"name":"测试活动"}},"zoneToActivity":{"normal":"event","ex":"event","s":"event"}}})).unwrap()
}
fn activity() -> ActivityData {
    serde_json::from_value(json!({"side_stories":[{"key":"SS","name":"测试活动","tip":"","starts_at":1000,"ends_at":3000,"timezone_offset":8,"stages":[]}],"resource_collection":null,"mini_games":[]})).unwrap()
}
fn player() -> Value {
    json!({"activity":[{"actId":"event","zones":[{"zoneId":"normal","clearedStage":3,"totalStage":3},{"zoneId":"ex","clearedStage":1,"totalStage":1},{"zoneId":"s","clearedStage":1,"totalStage":1}]}]})
}
fn normal_player() -> Value {
    let mut p = player();
    p["activity"][0]["zones"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
    p
}

#[test]
fn all_regions_infer_non_raid_progress_including_ex_s_but_never_raids() {
    let observed = progress::observe(&catalog(), &activity(), &player(), 1900, 2000);
    assert_eq!(observed.len(), 3);
    assert!(observed.iter().any(|p| p.zone_id == "normal"));
    let mut completed = BTreeMap::new();
    progress::extend(&mut completed, &observed);
    assert_eq!(completed["event"].len(), 5);
    for id in ["battle", "story", "tutorial", "ex", "s"] {
        assert!(completed["event"].contains(&(id.into(), false)));
    }
    assert!(completed["event"].iter().all(|(_, raid)| !raid));
}
#[test]
fn partial_zero_malformed_unknown_or_catalog_mismatched_counts_infer_nothing() {
    for case in [
        "partial",
        "zero",
        "negative",
        "string",
        "count_mismatch",
        "unknown_zone",
        "wrong_activity",
        "missing",
    ] {
        let mut p = normal_player();
        let row = &mut p["activity"][0];
        match case {
            "partial" => row["zones"][0]["clearedStage"] = json!(2),
            "zero" => row["zones"][0] = json!({"zoneId":"normal","clearedStage":0,"totalStage":0}),
            "negative" => row["zones"][0]["clearedStage"] = json!(-1),
            "string" => row["zones"][0]["clearedStage"] = json!("3"),
            "count_mismatch" => {
                row["zones"][0] = json!({"zoneId":"normal","clearedStage":4,"totalStage":4})
            }
            "unknown_zone" => row["zones"][0]["zoneId"] = json!("other"),
            "wrong_activity" => row["actId"] = json!("other"),
            "missing" => p = json!({}),
            _ => unreachable!(),
        }
        assert!(
            progress::observe(&catalog(), &activity(), &p, 1900, 2000).is_empty(),
            "{case}"
        );
    }
}
#[test]
fn duplicates_mixed_regions_and_closed_activities_are_not_completion_proof() {
    let mut p = normal_player();
    let duplicate = p["activity"][0]["zones"][0].clone();
    p["activity"][0]["zones"]
        .as_array_mut()
        .unwrap()
        .push(duplicate);
    assert!(progress::observe(&catalog(), &activity(), &p, 1900, 2000).is_empty());
    let mut c = catalog();
    c.stage_table["stages"]["battle"]["code"] = json!("TL-EX-2");
    assert!(progress::observe(&c, &activity(), &normal_player(), 1900, 2000).is_empty());
    assert!(progress::observe(&catalog(), &activity(), &normal_player(), 3001, 3001).is_empty());
}

#[test]
fn linear_unlock_order_infers_prefix_and_leaves_final_story_pending() {
    let mut c = catalog();
    for (id, parent) in [
        ("battle", None),
        ("tutorial", Some("battle")),
        ("story", Some("tutorial")),
    ] {
        c.stage_table["stages"][id]["unlockCondition"] = parent
            .map(|p| json!([{"stageId":p,"completeState":"PASS"}]))
            .unwrap_or(json!([]));
    }
    let mut p = normal_player();
    p["activity"][0]["zones"][0]["clearedStage"] = json!(2);
    let observed = progress::observe(&c, &activity(), &p, 1900, 2000);
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].stage_ids, ["battle", "tutorial"]);
    assert!(!observed[0].stage_ids.contains(&"story".into()));
    // Two interchangeable unlocked candidates cannot be identified by count alone.
    c.stage_table["stages"]["story"]["unlockCondition"] =
        json!([{"stageId":"battle","completeState":"PASS"}]);
    assert!(progress::observe(&c, &activity(), &p, 1900, 2000).is_empty());
}

#[test]
fn tl_fourteen_of_fifteen_identifies_the_last_story_without_guessing() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/tl-normal-progress.json")).unwrap();
    let mut c = catalog();
    c.stage_table["stages"] = fixture["stages"].clone();
    c.activity_table["zoneToActivity"] = json!({"act55side_zone1":"event"});
    let p = json!({"activity":[{"actId":"event","zones":[{"zoneId":"act55side_zone1","clearedStage":14,"totalStage":15}]}]});
    let proof = progress::observe(&c, &activity(), &p, 1900, 2000).remove(0);
    assert_eq!(proof.stage_ids.len(), 14);
    assert_eq!(proof.stage_ids.last().unwrap(), "act55side_10");
    assert!(!proof.stage_ids.contains(&"act55side_st04".into()));
}

#[test]
fn partial_ex_progress_identifies_only_a_uniquely_unlocked_non_raid_prefix() {
    let mut c = catalog();
    c.stage_table["stages"]["ex"]["unlockCondition"] = json!([]);
    c.stage_table["stages"]["ex2"] = json!({"stageId":"ex2","code":"TL-EX-2","zoneId":"ex","difficulty":"NORMAL","unlockCondition":[{"stageId":"ex","completeState":"PASS"}]});
    let p = json!({"activity":[{"actId":"event","zones":[{"zoneId":"ex","clearedStage":1,"totalStage":2}]}]});
    let observed = progress::observe(&c, &activity(), &p, 1900, 2000);
    assert_eq!(observed.len(), 1);
    assert_eq!(observed[0].stage_ids, ["ex"]);
    let mut completed = BTreeMap::new();
    progress::extend(&mut completed, &observed);
    assert!(completed["event"].contains(&("ex".into(), false)));
    assert!(!completed["event"].contains(&("ex".into(), true)));
    assert!(!completed["event"].contains(&("ex2".into(), false)));
}

#[test]
fn skland_progress_merges_with_verified_execution_facts() {
    let mut fresh = BTreeMap::from([(
        "event".into(),
        [
            ("battle".into(), false),
            ("ex".into(), false),
            ("ex".into(), true),
        ]
        .into_iter()
        .collect(),
    )]);
    progress::extend(
        &mut fresh,
        &progress::observe(&catalog(), &activity(), &player(), 1900, 2000),
    );
    assert!(fresh["event"].contains(&("battle".into(), false)));
    assert!(fresh["event"].contains(&("ex".into(), false)));
    assert!(fresh["event"].contains(&("ex".into(), true)));
}
