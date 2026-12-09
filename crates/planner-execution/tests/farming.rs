use planner_core::config::{
    Task as ScheduleTask,
    workspace::{DEFAULT_CONFIG, Documents},
};
use planner_execution::{
    BusinessStatus, ExecutionStatus,
    engine::execute,
    request::{DynamicContext, ExecutorRequest},
    resources::{AdmittedPlan, MaterializedPlan, PreparedTask},
};
use planner_planning::{
    Inventory,
    activity::{ActivityData, ActivityWindow, ResourceCollection, SideStory},
    catalog::GameCatalog,
    clearance::PreparedClearance,
    daily::{Attachment, DailyInputs, FrozenSources, build_daily_plan},
};
use planner_runtime::{
    Result,
    cancellation::Cancellation,
    core::{CallbackSink, CoreApi, RunSpec, Task},
    mumu::SessionProbe,
};
use serde_json::{Value, json};
use std::{collections::VecDeque, fs, path::Path, sync::Arc};

struct Session;
impl SessionProbe for Session {
    fn check(&self, _: &Path, _: u32) -> Result<()> {
        Ok(())
    }
}

struct Replay<'a> {
    version: &'static str,
    sink: Option<Arc<CallbackSink>>,
    tasks: Vec<Task>,
    fights: VecDeque<Vec<(i32, Value)>>,
    yield_after_first: Option<&'a Cancellation>,
}
impl CoreApi for Replay<'_> {
    fn version(&self) -> Result<String> {
        Ok(self.version.into())
    }
    fn prepare(&mut self, _: &RunSpec, sink: Arc<CallbackSink>) -> Result<()> {
        self.sink = Some(sink);
        Ok(())
    }
    fn connect(&mut self, _: &RunSpec) -> Result<()> {
        self.sink.as_ref().unwrap().consume(
            2,
            br#"{"what":"FastestWayToScreencap","details":{"method":"MumuExtras"}}"#,
        )
    }
    fn append(&mut self, task: &Task) -> Result<i32> {
        self.tasks.push(task.clone());
        Ok(self.tasks.len().try_into().unwrap())
    }
    fn start(&mut self) -> Result<()> {
        let id = self.tasks.len();
        let mut callbacks = vec![(10001, json!({}))];
        callbacks.extend(
            self.fights
                .pop_front()
                .expect("unexpected Fight submission"),
        );
        callbacks.push((10002, json!({})));
        for (message, mut event) in callbacks {
            event["taskchain"] = json!(self.tasks[id - 1].name);
            event["taskid"] = json!(id);
            self.sink
                .as_ref()
                .unwrap()
                .consume(message, &serde_json::to_vec(&event).unwrap())?;
        }
        if id == 1
            && let Some(cancel) = self.yield_after_first
        {
            cancel.request_yield();
        }
        Ok(())
    }
    fn running(&self) -> Result<bool> {
        Ok(false)
    }
    fn stop(&mut self) -> Result<()> {
        Ok(())
    }
}

fn request(
    root: &Path,
    core_config: &str,
    event: Option<(&GameCatalog, &PreparedClearance, SideStory)>,
) -> ExecutorRequest {
    let mut schedule = Documents {
        daemon: DEFAULT_CONFIG.into(),
        accounts: [(
            "fixture".into(),
            format!("name='fixture'\n{core_config}\n[[schemes]]\nid='daily'\ntasks=['rewards']"),
        )]
        .into(),
    }
    .compile(Path::new("config.toml"))
    .unwrap()
    .schedules
    .remove(0);
    schedule.session = Default::default();
    schedule.inventory = planner_core::config::InventoryConfig {
        chips: planner_core::config::OrderedTargets(vec![("3261".into(), 20), ("3231".into(), 20)]),
        purchase_certificates: 2000,
        lmd: 0,
        skill_summaries: [0, 0, 0],
        carbons: [0, 0, 0],
        materials: std::collections::BTreeMap::from([
            ("T2".into(), planner_core::config::StockTarget::Count(100)),
            ("T3".into(), planner_core::config::StockTarget::Count(100)),
        ]),
    };
    schedule.tasks = vec![toml::from_str::<ScheduleTask>(
        "type='Fight'\nstrategy='expert'\npriority=['chips','purchase_certificates']\nmaterial_stages={}\nfallback_stages=['1-7']",
    ).unwrap()];
    let (catalog, clearance, side_stories) = event
        .map_or((None, None, vec![]), |(catalog, clearance, story)| {
            (Some(catalog), Some(clearance), vec![story])
        });
    if clearance.is_some() {
        schedule
            .tasks
            .insert(0, toml::from_str("type='Clearance'").unwrap());
    }
    let activity = ActivityData {
        side_stories,
        resource_collection: Some(ResourceCollection {
            window: ActivityWindow {
                starts_at: 0,
                ends_at: i64::MAX,
                timezone_offset: 8,
            },
            tip: String::new(),
            is_resource_collection: true,
        }),
        mini_games: vec![],
    };
    let inventory = Inventory::try_from(
        [
            ("3261".into(), 19),
            ("3231".into(), 19),
            ("4006".into(), 1999),
        ]
        .into_iter()
        .collect::<std::collections::BTreeMap<_, _>>(),
    )
    .unwrap();
    let plan = build_daily_plan(
        &schedule,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            activity: Some(&activity),
            inventory: Some(&inventory),
            catalog,
            clearance,
            ..Default::default()
        },
    )
    .unwrap();
    request_from_plan(root, plan)
}

fn request_from_plan(root: &Path, plan: planner_planning::daily::DailyPlan) -> ExecutorRequest {
    let shared = root.join("shared");
    fs::create_dir(&shared).unwrap();
    let library = shared.join("core");
    fs::write(&library, b"Core callback replay").unwrap();
    let work_dir = root.join("attempt");
    fs::create_dir(&work_dir).unwrap();
    let admitted = AdmittedPlan::freeze(plan).unwrap();
    let files: std::collections::BTreeMap<_, _> = admitted
        .plan
        .attachments
        .iter()
        .map(|(name, attachment)| {
            let Attachment::Json(document) = attachment else {
                panic!("expected a copilot JSON")
            };
            let path = work_dir.join(name);
            fs::write(&path, serde_json::to_vec(document).unwrap()).unwrap();
            (name.clone(), path)
        })
        .collect();
    let tasks: Vec<_> = admitted
        .plan
        .tasks
        .iter()
        .map(|task| {
            let mut params = json!(task.params);
            if let Some(file) = params["filename"]
                .as_str()
                .and_then(|name| name.strip_prefix("@file:"))
            {
                let path: &std::path::PathBuf = &files[file];
                params["filename"] = json!(path);
            }
            PreparedTask {
                business_id: task.business_id.clone(),
                original_type: task.task_type.clone(),
                core: Task::new(&task.task_type, params),
            }
        })
        .collect();
    let prepared = MaterializedPlan {
        core_library: library.clone(),
        client_type: "Official".into(),
        root: work_dir.clone(),
        resources: vec![shared.clone()],
        files,
        file_sha256: admitted.attachment_sha256.clone(),
        artifact_sha256: Default::default(),
        tasks,
        admitted,
    };
    let spec = RunSpec {
        attempt_id: "farming-replay".into(),
        library,
        expected_core_version: "6.23.3".into(),
        resources: vec![shared],
        callbacks: work_dir.join("callbacks.jsonl"),
        work_dir,
        transport: planner_runtime::device::CoreTransport::mumu12(root.join("mumu"), 1),
        adb: root.join("adb"),
        address: "fixture".into(),
        touch_mode: "MiniTouch".into(),
        client_type: "Official".into(),
        tasks: vec![],
        core: Default::default(),
        ocr: None,
        instance_options: Default::default(),
        execution_timeout_seconds: 5,
    };
    ExecutorRequest::new(&spec, prepared, DynamicContext::default()).unwrap()
}

fn stage_drops(stage: &str, counts: &[(&str, u64)]) -> (i32, Value) {
    let stats: Vec<_> = counts
        .iter()
        .map(|(id, n)| json!({"itemId":id,"quantity":n}))
        .collect();
    (
        20003,
        json!({
            "subtask":"StageDropsTask", "what":"StageDrops",
            "details":{
                "stage":{"stageCode":stage,"stageId":"fixture_stage"}, "stars":3, "cur_times":1,
                "stats":stats, "drops":stats,
            }
        }),
    )
}
fn medicine(expiring: bool, count: u64) -> (i32, Value) {
    (
        20003,
        json!({
            "subtask":"MedicineCounterTask","what":"UseMedicine",
            "details":{"count":count,"is_expiring":expiring}
        }),
    )
}
fn node(name: &str) -> (i32, Value) {
    (
        20002,
        json!({"subtask":"ProcessTask","details":{"task":name}}),
    )
}

#[test]
fn rotates_from_chips_to_certificates_to_fallback_in_one_business() {
    let dir = tempfile::tempdir().unwrap();
    let mut request = request(dir.path(), "[core.Fight]\nmedicine=2\nstone=1", None);
    request.spec.expected_core_version = "6.23.3+patches.8".into();
    let stone: planner_runtime::core::CallbackEvent = serde_json::from_str(
        include_str!("fixtures/patched-core.jsonl")
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    let mut api = Replay {
            version: "6.23.3+patches.8",
        sink: None,
        tasks: vec![],
        fights: [
            vec![
                medicine(false, 1),
                (stone.message, stone.payload),
                stage_drops("PR-A-1", &[("3231", 1)]),
                stage_drops("PR-A-1", &[("3231", 1), ("3261", 1)]),
            ],
            vec![
                medicine(false, 1),
                medicine(true, 2),
                stage_drops("AP-5", &[("4006", 20)]),
            ],
            vec![(20003, json!({"what":"FightStopped","details":{"reason":"insufficient_sanity","times_finished":0}}))],
        ]
        .into(),
        yield_after_first: None,
    };
    let (result, report) = execute(&mut api, &request, &Session, &Cancellation::new()).unwrap();
    assert_eq!(result.status, ExecutionStatus::Finished);
    assert_eq!(report.task_ids, [1, 2, 3]);
    assert_eq!(result.businesses[0].task_ids, [1, 2, 3]);
    assert_eq!(result.businesses[0].status, BusinessStatus::Succeeded);
    assert_eq!(result.businesses[0].details["observed_settlements"], 3);
    assert_eq!(api.tasks[0].params["stage"], "PR-A-1");
    assert_eq!(api.tasks[0].params["drops"], json!({"3261":1}));
    assert_eq!(api.tasks[1].params["stage"], "AP-5");
    assert_eq!(api.tasks[1].params["drops"], json!({"4006":1}));
    assert_eq!(api.tasks[1].params["medicine"], 1);
    assert_eq!(api.tasks[1].params["stone"], 0);
    assert_eq!(api.tasks[2].params["stage"], "1-7");
    assert!(api.tasks[2].params.get("drops").is_none());
    assert_eq!(api.tasks[2].params["medicine"], 0);
    assert_eq!(api.tasks[2].params["medicine_expire_days"], 2);
}

#[test]
fn incomplete_evidence_yield_and_fixed_core_parameters_stop_rotation() {
    for (stage, drops, core_config, yield_early) in [
        ("PR-A-1", &[][..], "", false),
        ("PR-B-1", &[("3261", 1)][..], "", false),
        ("PR-A-1", &[("3261", 1)][..], "", true),
        ("PR-A-1", &[("3261", 1)][..], "[core.Fight]\ntimes=3", false),
        (
            "1-7",
            &[("3261", 1)][..],
            "[core.Fight]\nstage='1-7'\ndrops={3261=10}",
            false,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let request = request(dir.path(), core_config, None);
        let cancel = Cancellation::new();
        let mut api = Replay {
            version: "6.23.3",
            sink: None,
            tasks: vec![],
            fights: [vec![stage_drops(stage, drops)]].into(),
            yield_after_first: yield_early.then_some(&cancel),
        };
        let (result, report) = execute(&mut api, &request, &Session, &cancel).unwrap();
        assert_eq!(report.task_ids, [1]);
        assert_eq!(
            result.status,
            if yield_early {
                ExecutionStatus::Yielded
            } else {
                ExecutionStatus::Finished
            }
        );
        if stage == "1-7" {
            assert_eq!(api.tasks[0].params["stage"], "1-7");
            assert_eq!(api.tasks[0].params["drops"], json!({"3261":10}));
        }
    }
}

#[test]
fn first_clear_this_run_makes_an_event_farm_available_despite_a_missing_job() {
    use planner_planning::{
        activity::RecommendedStage,
        clearance::{MissingCopilot, prepare_clearance},
        copilot::Script,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut catalog: GameCatalog = serde_json::from_str(include_str!(
        "../../planner-planning/tests/fixtures/clearance-catalog.json"
    ))
    .unwrap();
    catalog.activity_table["basicInfo"]["event"]["endTime"] = json!(i64::MAX - 1);
    catalog.zone_table["zoneValidInfo"]["zone"]["endTs"] = json!(i64::MAX - 1);
    for (id, code) in [("act_01", "EV-1"), ("act_02", "EV-2")] {
        catalog.stage_table["stages"][id]["code"] = json!(code);
        catalog.stage_table["stages"][id]["hardStagedId"] = Value::Null;
    }
    let story = SideStory {
        key: "SS".into(),
        name: "测试活动".into(),
        tip: String::new(),
        window: ActivityWindow {
            starts_at: 1000,
            ends_at: i64::MAX - 1,
            timezone_offset: 8,
        },
        stages: vec![RecommendedStage {
            value: "EV-1".into(),
            display: "活动材料".into(),
            drop: "30012".into(),
        }],
        minimum_required: None,
    };
    let activity = ActivityData {
        side_stories: vec![story.clone()],
        resource_collection: None,
        mini_games: vec![],
    };
    let mut clearance = prepare_clearance(
        &[Script {
            id: 1,
            document: json!({"stage_name":"act_01","actions":[],"opers":[],"groups":[]}),
        }],
        &catalog,
        &activity,
        2000,
        Some("event"),
    )
    .unwrap();
    clearance.plan.missing_copilots.push(MissingCopilot {
        stage: ("act_02".into(), false),
        code: "EV-2".into(),
        region: "normal".into(),
    });
    let request = request(dir.path(), "", Some((&catalog, &clearance, story)));
    assert_eq!(request.prepared.admitted.plan.farming[0].stage, "PR-A-1");
    let file = &request.prepared.files["clearance-1.json"];
    let mut api = Replay {
            version: "6.23.3",
        sink: None,
        tasks: vec![],
        fights: [
            vec![], vec![], vec![], vec![node("Map")],
            vec![
                (20003, json!({"what":"CopilotListLoadTaskFileSuccess","details":{"id":0,"file_name":file,"stage_name":"act_01"}})),
                (20002, json!({"subtask":"ProcessTask","first":["Copilot@WaitUntilEndOfAction"],"details":{"task":"StageDrops-Stars-3"}})),
            ],
            vec![stage_drops("EV-1", &[("30012",1)])],
        ].into(),
        yield_after_first: None,
    };
    let (result, _) = execute(&mut api, &request, &Session, &Cancellation::new()).unwrap();
    assert_eq!(result.status, ExecutionStatus::Failed);
    assert_eq!(
        result.businesses[0].status,
        planner_execution::BusinessStatus::Failed
    );
    assert_eq!(
        result.businesses[1].status,
        planner_execution::BusinessStatus::Succeeded
    );
    assert!(result.ledger.iter().any(|event| matches!(event,
        planner_execution::LedgerEvent::StageCleared { stage_id, is_raid: false, .. }
        if stage_id == "act_01"
    )));
    assert!(api.tasks.iter().all(|task| task.name != "Clearance"));
    assert_eq!(api.tasks[4].name, "Copilot");
    assert_eq!(api.tasks[5].params["stage"], "EV-1");
    assert_eq!(
        result.businesses[1].details["dynamic"]["farming"]["stage"],
        "EV-1"
    );
}

#[test]
fn explicit_reopen_clearance_submits_one_proxy_and_records_a_window_bound_win() {
    use planner_execution::LedgerEvent;
    use planner_planning::clearance::prepare_reopen;

    let mut catalog: GameCatalog = serde_json::from_str(include_str!(
        "../../planner-planning/tests/fixtures/clearance-catalog.json"
    ))
    .unwrap();
    catalog.zone_table["zoneValidInfo"]["zone"]["endTs"] = json!(i64::MAX - 1);
    catalog.stage_table["stages"]["act_01"]["code"] = json!("EV-1");
    catalog.stage_table["stages"]["act_02"]["code"] = json!("EV-EX-8");
    let story = SideStory {
        key: "SSReopen".into(),
        name: "测试活动".into(),
        tip: String::new(),
        window: ActivityWindow {
            starts_at: 1000,
            ends_at: i64::MAX - 1,
            timezone_offset: 8,
        },
        stages: vec![],
        minimum_required: None,
    };
    let clearance = prepare_reopen(
        &catalog,
        &story,
        "event",
        &[(String::from("act_02"), true)].into(),
        &Default::default(),
        2000,
    )
    .unwrap();
    assert_eq!(clearance.plan.targets.len(), 1);

    let mut schedule = Documents {
        daemon: DEFAULT_CONFIG.into(),
        accounts: [(
            "fixture".into(),
            "name='fixture'\n[[schemes]]\nid='补三星'\ntasks=['clearance']".into(),
        )]
        .into(),
    }
    .compile(Path::new("config.toml"))
    .unwrap()
    .schedules
    .remove(0);
    schedule.session = Default::default();
    schedule.core = serde_json::from_value(json!({"Fight":{"medicine":2}})).unwrap();
    let plan = build_daily_plan(
        &schedule,
        2000,
        &FrozenSources::default(),
        DailyInputs {
            clearance: Some(&clearance),
            ..Default::default()
        },
    )
    .unwrap();
    let root = tempfile::tempdir().unwrap();
    let request = request_from_plan(root.path(), plan);
    let mut clicked = node("ClickedCorrectStage");
    clicked.1["details"]["result"] = json!({"text":"EV-1"});
    let mut settlement = stage_drops("EV-1", &[("30012", 1)]);
    settlement.1["details"]["stage"]["stageId"] = json!("act_01_rep");
    let mut api = Replay {
        version: "6.23.3",
        sink: None,
        tasks: vec![],
        fights: [
            vec![],
            vec![],
            vec![],
            vec![node("Map")],
            vec![clicked, node("UsePrtsSuccessCheck")],
            vec![settlement],
        ]
        .into(),
        yield_after_first: None,
    };
    let (outcome, _) = execute(&mut api, &request, &Session, &Cancellation::new()).unwrap();
    assert_eq!(
        outcome.status,
        ExecutionStatus::Finished,
        "{:?}",
        outcome.businesses
    );
    let [business] = outcome.businesses.as_slice() else {
        panic!("expected one clearance business");
    };
    assert_eq!(business.status, BusinessStatus::Succeeded);
    assert_eq!(api.tasks[5].name, "Fight");
    assert_eq!(api.tasks[5].params["times"], 1);
    assert_eq!(api.tasks[5].params["medicine"], 2);
    assert!(api.tasks[5].params.get("stage").is_none());
    assert!(outcome.ledger.iter().any(|event| matches!(event, LedgerEvent::ReopenStageCompleted {
        activity_id, stage_id, is_raid: false, available_from: 1000, available_until, ..
    } if activity_id == "event" && stage_id == "act_01" && *available_until == story.window.ends_at)));
}

#[test]
fn optional_sss_formation_submits_only_native_sss_copilot() {
    for policy in ["", "tool_men = {}"] {
        let mut schedule = Documents {
            daemon: DEFAULT_CONFIG.into(),
            accounts: [("fixture".into(), format!(
                "name='fixture'\n[[schemes]]\nid='保全'\ntasks=['sss']\n[schemes.sss]\nfile='sss.json'\n{policy}"
            ))].into(),
        }.compile(Path::new("config.toml")).unwrap().schedules.remove(0);
        schedule.session = Default::default();
        let mut sources = FrozenSources::default();
        sources.documents.insert(
            schedule.tasks[0].file.clone().unwrap(),
            json!({"type":"SSS"}),
        );
        let plan = build_daily_plan(&schedule, 2000, &sources, DailyInputs::default()).unwrap();
        assert!(plan.sss.is_empty());
        assert!(plan.resource_tasks.is_empty());

        let root = tempfile::tempdir().unwrap();
        let request = request_from_plan(root.path(), plan);
        let mut api = Replay {
            version: "6.23.3",
            sink: None,
            tasks: vec![],
            fights: [vec![]].into(),
            yield_after_first: None,
        };
        let (result, _) = execute(&mut api, &request, &Session, &Cancellation::new()).unwrap();
        assert_eq!(result.status, ExecutionStatus::Finished);
        assert_eq!(
            api.tasks
                .iter()
                .map(|task| task.name.as_str())
                .collect::<Vec<_>>(),
            ["SSSCopilot"]
        );
        assert_eq!(
            api.tasks[0].params["filename"],
            json!(request.prepared.files["task-0.json"])
        );
    }
}

#[test]
fn stock_farming_rejects_patch_requirements_before_append() {
    for (config, reason) in [
        ("stone=1", "core_patch_required:use_stone"),
        (
            "stage='SSReopen-OS'",
            "core_patch_required:sidestory_reopen_stage_limit",
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let request = request(directory.path(), &format!("[core.Fight]\n{config}"), None);
        let mut api = Replay {
            version: "6.23.3",
            sink: None,
            tasks: vec![],
            fights: Default::default(),
            yield_after_first: None,
        };
        let (result, report) = execute(&mut api, &request, &Session, &Cancellation::new()).unwrap();
        assert_eq!(result.status, ExecutionStatus::Failed);
        assert_eq!(result.businesses[0].reason, reason);
        assert!(report.task_ids.is_empty());
        assert!(api.tasks.is_empty());
    }
}

#[test]
fn malformed_use_stone_consumes_the_remaining_allowance() {
    let directory = tempfile::tempdir().unwrap();
    let mut request = request(directory.path(), "[core.Fight]\nstone=2", None);
    request.spec.expected_core_version = "6.23.3+patches.8".into();
    let mut api = Replay {
        version: "6.23.3+patches.8",
        sink: None,
        tasks: vec![],
        fights: [
            vec![
                (20003, json!({"what":"UseStone","details":{"count":-1}})),
                stage_drops("PR-A-1", &[("3261", 1)]),
            ],
            vec![stage_drops("AP-5", &[])],
        ]
        .into(),
        yield_after_first: None,
    };
    let (result, _) = execute(&mut api, &request, &Session, &Cancellation::new()).unwrap();
    assert_eq!(result.status, ExecutionStatus::Finished);
    assert_eq!(api.tasks[0].params["stone"], 2);
    assert_eq!(api.tasks[1].params["stone"], 0);
}

#[test]
fn stock_farming_rotates_with_zero_stone_and_native_drops() {
    let directory = tempfile::tempdir().unwrap();
    let request = request(directory.path(), "[core.Fight]\nstone=0", None);
    let mut api = Replay {
        version: "6.23.3",
        sink: None,
        tasks: vec![],
        fights: [
            vec![stage_drops("PR-A-1", &[("3261", 1), ("3231", 1)])],
            vec![stage_drops("AP-5", &[("4006", 20)])],
            vec![stage_drops("1-7", &[])],
        ]
        .into(),
        yield_after_first: None,
    };
    let (result, report) = execute(&mut api, &request, &Session, &Cancellation::new()).unwrap();
    assert_eq!(result.status, ExecutionStatus::Finished);
    assert_eq!(report.task_ids, [1, 2, 3]);
    assert!(api.tasks.iter().all(|task| task.params["stone"] == 0));
}
