use planner_core::config::workspace::{DEFAULT_CONFIG, Documents, SssCandidate};
use planner_planning::{
    copilot::OperatorRoster,
    daily::{DailyInputs, FrozenSources, build_daily_plan},
    sss::select_operators,
};
use serde_json::json;
use std::{collections::BTreeMap, path::Path};

fn candidate(name: impl Into<String>, skill: u8) -> SssCandidate {
    SssCandidate {
        name: name.into(),
        skill,
    }
}

#[test]
fn reserves_core_and_fills_each_role_by_account_training() {
    let job = json!({
        "type":"SSS", "stage_name":"日达诺夫园区",
        "opers":[{"name":"核心","skill":2}],
        "groups":[{"name":"补位","opers":[{"name":"未持有","skill":1},{"name":"替补","skill":1}]}],
        "tool_men":{"Pioneer":18}
    });
    let mut candidates = Vec::new();
    let mut roster = BTreeMap::new();
    for index in 0..19 {
        let name = format!("先锋{index}");
        candidates.push(candidate(&name, 2));
        roster.insert(
            name,
            json!({
                "elite": if index == 18 { 0 } else { 2 },
                "level": 40 + index, "skill_level": 7, "mastery": [0, 3]
            }),
        );
    }
    for name in ["核心", "替补"] {
        candidates.push(candidate(name, 2));
        roster.insert(
            name.into(),
            json!({"elite":2,"level":90,"skill_level":7,"mastery":[3,3]}),
        );
    }
    let roster: OperatorRoster = serde_json::from_value(json!(roster)).unwrap();
    let mut lists = BTreeMap::from([("先锋".into(), candidates)]);
    let (fixed, picked) = select_operators(&job, &lists, &roster).unwrap();
    assert_eq!(picked.len(), 20);
    assert_eq!(picked[0].name, "核心");
    assert_eq!(picked[1].name, "替补");
    assert_eq!(picked[2].name, "先锋17");
    assert_eq!(picked[19].name, "先锋0");
    assert_eq!(
        fixed["groups"][0]["opers"],
        json!([{"name":"替补","skill":1}])
    );
    lists.get_mut("先锋").unwrap().remove(0);
    assert!(
        select_operators(&job, &lists, &roster)
            .unwrap_err()
            .to_string()
            .contains("需要 18 名")
    );
}

#[test]
fn configured_scheme_freezes_custom_and_native_boundaries() {
    let docs = Documents {
        daemon: format!("{DEFAULT_CONFIG}\n[sss.tool_men]\n\"先锋\" = []\n"),
        accounts: BTreeMap::from([("fixture".into(),
            "name='fixture'\n[[schemes]]\nid='保全'\ntasks=['sss']\n[schemes.sss]\nfile='job.json'\n".into())]),
    };
    let schedule = docs
        .compile(Path::new("config.toml"))
        .unwrap()
        .schedules
        .remove(0);
    let job = json!({"type":"SSS","stage_name":"日达诺夫园区","buff":"可充能督战音响",
        "equipment":["A","A","B","A","A","A","A","A"],"strategy":"优选策略",
        "tool_men":{"先锋":0},"opers":(0..20).map(|i|json!({"name":format!("干员{i}"), "skill":1})).collect::<Vec<_>>()});
    let roster = OperatorRoster(
        (0..20)
            .map(|i| {
                (
                    format!("干员{i}"),
                    serde_json::from_value(
                        json!({"elite":2,"level":80,"skill_level":7,"mastery":[0,0,0]}),
                    )
                    .unwrap(),
                )
            })
            .collect(),
    );
    let sources_path = schedule.tasks[0].file.clone().unwrap();
    let mut sources = FrozenSources::default();
    sources
        .insert_json_bytes(sources_path, &serde_json::to_vec(&job).unwrap())
        .unwrap();
    let p = build_daily_plan(
        &schedule,
        2000,
        &sources,
        DailyInputs {
            sss_roster: Some(&roster),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(p.sss[0].operators.len(), 20);
    assert!(p.sss[0].equipment_b[2]);
    assert_eq!(
        p.tasks
            .iter()
            .map(|t| t.task_type.as_str())
            .collect::<Vec<_>>(),
        ["StartUp", "SSSCopilot", "CloseDown"]
    );
    assert_eq!(
        p.resource_tasks["Planner@SSS0@Strategy"]["next"],
        json!(["Planner@SSS0@DismissStrategy"])
    );
    assert_eq!(
        p.resource_tasks["Planner@SSS0@DismissStrategy"]["next"],
        json!(["Planner@SSS0@StrategyVerified"])
    );
    assert_eq!(p.tasks[1].params["filename"], "@file:task-0.json");
}

#[test]
fn explicit_empty_tool_men_clears_inherited_formation_for_this_scheme() {
    let docs = Documents {
        daemon: format!("{DEFAULT_CONFIG}\n[sss.tool_men]\n\"先锋\" = [{{name='芬',skill=1}}]\n"),
        accounts: BTreeMap::from([("fixture".into(),
            "name='fixture'\n[sss]\nfile='job.json'\n[[schemes]]\nid='使用编队'\ntasks=['sss']\n[schemes.sss]\ntool_men={}\n[[schemes]]\nid='自动编队'\ntasks=['sss']\n".into())]),
    };
    let config = docs.compile(Path::new("config.toml")).unwrap();
    let task = |id: &str| {
        &config
            .schedules
            .iter()
            .find(|schedule| schedule.id.ends_with(id))
            .unwrap()
            .tasks[0]
    };
    assert!(task("使用编队").sss_formation().is_none());
    assert!(task("自动编队").sss_formation().is_some());
}

#[test]
fn active_season_and_builtin_tool_men_merge() {
    let table = json!({
        "seasonInfos": {
            "tower_season_12": {
                "startTs": 1786824000,
                "endTs": 1797364799,
                "towers": ["tower_n_10", "tower_n_21"]
            }
        },
        "towers": {
            "tower_n_10": {"name": "荒废灯塔"},
            "tower_n_21": {"name": "日达诺夫园区"}
        }
    });
    let season = planner_planning::sss::active_season(&table, 1796700000).unwrap();
    assert_eq!(season.season_id, "tower_season_12");
    assert_eq!(season.towers.len(), 2);
    assert_eq!(season.towers[0].name, "荒废灯塔");
    assert_eq!(season.towers[1].name, "日达诺夫园区");
    assert!(planner_planning::sss::active_season(&table, 1800000000).is_none());

    let defaults = planner_planning::sss::default_tool_men();
    assert_eq!(defaults.len(), 8);
    let mut seen = std::collections::BTreeSet::new();
    for list in defaults.values() {
        assert!(list.len() >= 13);
        for c in list {
            assert!((1..=3).contains(&c.skill));
            assert!(
                seen.insert(c.name.clone()),
                "duplicate candidate {}",
                c.name
            );
        }
    }
    let custom = BTreeMap::from([(
        "vanguard".to_owned(),
        vec![planner_core::config::workspace::SssCandidate {
            name: "桃金娘".into(),
            skill: 1,
        }],
    )]);
    let merged = planner_planning::sss::merged_tool_men(Some(&custom));
    assert_eq!(merged["先锋"].len(), 1);
    assert_eq!(merged["先锋"][0].name, "桃金娘");
    assert!(merged["狙击"].len() >= 10);
}

#[test]
fn auto_sss_skips_when_skland_rewards_complete() {
    let docs = Documents {
        daemon: DEFAULT_CONFIG.into(),
        accounts: BTreeMap::from([(
            "fixture".into(),
            "name='fixture'\n[[schemes]]\nid='日常'\ntasks=['sss']\n".into(),
        )]),
    };
    let config = docs.compile(Path::new("config.toml")).unwrap();
    let schedule = &config.schedules[0];
    let auto = planner_planning::daily::SssAutoInput {
        reward_complete: true,
        season: None,
        pending_slots: vec![],
        proxy_target: None,
        proxy_runs: 0,
    };
    let plan = build_daily_plan(
        schedule,
        1796700000,
        &FrozenSources::default(),
        DailyInputs {
            sss_auto: Some(&auto),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(plan.tasks.is_empty());
    assert!(plan.failures.is_empty());
    assert!(matches!(
        &plan.businesses[0].state,
        planner_planning::daily::PreparedState::Skipped { reason } if reason == "sss_already_complete"
    ));

    // Verify proxy mode builds proxy navigation without requiring a copilot JSON file.
    let season = planner_planning::sss::ActiveSssSeason {
        season_id: "tower_season_12".into(),
        start_ts: 1786824000,
        end_ts: 1797364799,
        towers: vec![
            planner_planning::sss::ActiveSssTower {
                id: "tower_n_10".into(),
                name: "荒废灯塔".into(),
            },
            planner_planning::sss::ActiveSssTower {
                id: "tower_n_21".into(),
                name: "日达诺夫园区".into(),
            },
        ],
    };
    let proxy_auto = planner_planning::daily::SssAutoInput {
        reward_complete: false,
        season: Some(season.clone()),
        pending_slots: vec![],
        proxy_target: Some(("tower_n_21".into(), "日达诺夫园区".into())),
        proxy_runs: 2,
    };
    let proxy_plan = build_daily_plan(
        schedule,
        1796700000,
        &FrozenSources::default(),
        DailyInputs {
            sss_auto: Some(&proxy_auto),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(proxy_plan.failures.is_empty());
    assert_eq!(proxy_plan.sss.len(), 1);
    assert!(proxy_plan.sss[0].proxy);
    assert_eq!(proxy_plan.sss[0].proxy_runs, 2);
    assert!(proxy_plan.sss[0].emergency);
    assert!(proxy_plan.sss[0].claim_missions);

    // Verify multi-slot big-cycle plan queues normal + emergency for each map in order,
    // plus fallback proxy only when zero copilot runs are triggered.
    let multi_auto = planner_planning::daily::SssAutoInput {
        reward_complete: false,
        season: Some(season),
        pending_slots: vec![
            planner_planning::daily::SssAutoSlot {
                tower_id: "tower_n_10".into(),
                stage_name: "荒废灯塔".into(),
                emergency: false,
                copilot_document: None,
            },
            planner_planning::daily::SssAutoSlot {
                tower_id: "tower_n_10".into(),
                stage_name: "荒废灯塔".into(),
                emergency: true,
                copilot_document: None,
            },
            planner_planning::daily::SssAutoSlot {
                tower_id: "tower_n_21".into(),
                stage_name: "日达诺夫园区".into(),
                emergency: false,
                copilot_document: None,
            },
            planner_planning::daily::SssAutoSlot {
                tower_id: "tower_n_21".into(),
                stage_name: "日达诺夫园区".into(),
                emergency: true,
                copilot_document: None,
            },
        ],
        proxy_target: Some(("tower_n_10".into(), "荒废灯塔".into())),
        proxy_runs: 2,
    };
    let multi_plan = build_daily_plan(
        schedule,
        1796700000,
        &FrozenSources::default(),
        DailyInputs {
            sss_auto: Some(&multi_auto),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(multi_plan.failures.is_empty());
    assert_eq!(multi_plan.sss.len(), 5);
    assert_eq!(
        multi_plan.sss[..4]
            .iter()
            .map(|f| (f.tower_id.as_deref().unwrap(), f.emergency, f.proxy))
            .collect::<Vec<_>>(),
        vec![
            ("tower_n_10", false, false),
            ("tower_n_10", true, false),
            ("tower_n_21", false, false),
            ("tower_n_21", true, false),
        ]
    );
    assert!(multi_plan.sss[4].proxy);
    assert_eq!(multi_plan.sss[4].proxy_runs, 2);
}

#[test]
fn fight_with_sss_orders_annihilation_sss_fight_and_skips_when_unavailable_or_cooled_down() {
    let docs = Documents {
        daemon: DEFAULT_CONFIG.replacen("sss = false", "sss = true", 1),
        accounts: BTreeMap::from([(
            "fixture".into(),
            "name='fixture'\n[[schemes]]\nid='complete'\ntasks=['fight']\n[[schemes]]\nid='explicit'\ntasks=['fight','sss']\n".into(),
        )]),
    };
    let compiled = docs.compile(Path::new("config.toml")).unwrap();
    let complete = compiled
        .schedules
        .iter()
        .find(|s| s.id.ends_with("complete"))
        .unwrap();
    assert_eq!(
        complete
            .tasks
            .iter()
            .map(|t| (t.task_type.as_str(), t.annihilation(), t.strategy))
            .collect::<Vec<_>>(),
        vec![
            ("Fight", true, planner_core::config::Strategy::Expert),
            ("SSSCopilot", false, planner_core::config::Strategy::Expert),
            ("Fight", false, planner_core::config::Strategy::Expert),
        ]
    );

    // Explicit `sss` alongside `fight` must not emit duplicate SSSCopilot tasks.
    let explicit = compiled
        .schedules
        .iter()
        .find(|s| s.id.ends_with("explicit"))
        .unwrap();
    assert_eq!(
        explicit
            .tasks
            .iter()
            .filter(|t| t.task_type == "SSSCopilot")
            .count(),
        1
    );

    // Expert SSSCopilot (inside fight) skips cleanly when sss_auto data is unavailable.
    let activity = planner_planning::activity::ActivityData {
        side_stories: vec![],
        mini_games: vec![],
        resource_collection: None,
    };
    let inventory = planner_planning::Inventory::observe(&json!({"items": []})).unwrap();
    let plan = build_daily_plan(
        complete,
        1796700000,
        &FrozenSources::default(),
        DailyInputs {
            activity: Some(&activity),
            inventory: Some(&inventory),
            sss_auto: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(plan.failures.is_empty());
    let sss_biz = plan
        .businesses
        .iter()
        .find(|b| {
            matches!(
                &b.kind,
                planner_planning::daily::BusinessKind::Configured { task_type, .. }
                    if task_type == "SSSCopilot"
            )
        })
        .unwrap();
    assert!(matches!(
        &sss_biz.state,
        planner_planning::daily::PreparedState::Skipped { reason } if reason == "sss_unavailable"
    ));

    // Same-day proxy shortage cooldown (proxy_runs == 0 while rewards incomplete) skips cleanly.
    let cooled = planner_planning::daily::SssAutoInput {
        reward_complete: false,
        season: None,
        pending_slots: vec![],
        proxy_target: Some(("tower_n_10".into(), "荒废灯塔".into())),
        proxy_runs: 0,
    };
    let cooled_plan = build_daily_plan(
        complete,
        1796700000,
        &FrozenSources::default(),
        DailyInputs {
            activity: Some(&activity),
            inventory: Some(&inventory),
            sss_auto: Some(&cooled),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(cooled_plan.failures.is_empty());
    let cooled_biz = cooled_plan
        .businesses
        .iter()
        .find(|b| {
            matches!(
                &b.kind,
                planner_planning::daily::BusinessKind::Configured { task_type, .. }
                    if task_type == "SSSCopilot"
            )
        })
        .unwrap();
    assert!(matches!(
        &cooled_biz.state,
        planner_planning::daily::PreparedState::Skipped { reason }
            if reason == "sss_proxy_shortage_cooldown"
    ));
}
