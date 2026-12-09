#![cfg(windows)]
use planner_core::config::{
    GpuAdapter, Ocr,
    workspace::{DEFAULT_CONFIG, Documents},
};
use planner_execution::{resources::*, runner::*, *};
use planner_planning::daily::{self, Attachment, DailyInputs, FrozenSources};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    core::{DynamicCore, RunSpec, Task},
    mumu::SessionProbe,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
fn plan(tasks: &[(&str, Value)]) -> daily::DailyPlan {
    let mut schedule = Documents {
        daemon: DEFAULT_CONFIG.into(),
        accounts: [(
            "fixture".into(),
            "name='fixture'\n[[schemes]]\nid='daily'\ntasks=['rewards']".into(),
        )]
        .into(),
    }
    .compile(Path::new("config.toml"))
    .unwrap()
    .schedules
    .remove(0);
    // These executor tests isolate the supplied native task chain and resource layout.
    schedule.session = Default::default();
    schedule.core = Default::default();
    schedule.options = Default::default();
    schedule.client_type = None;
    let template = schedule.tasks.pop().unwrap();
    schedule.tasks = tasks
        .iter()
        .map(|(kind, _)| {
            let mut task = template.clone();
            task.task_type = (*kind).into();
            task
        })
        .collect();
    let mut p = daily::build_daily_plan(
        &schedule,
        2000,
        &FrozenSources::default(),
        DailyInputs::default(),
    )
    .unwrap();
    for (task, (_, params)) in p.tasks.iter_mut().zip(tasks) {
        task.params = params
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
    }
    p
}
fn fixture() -> &'static PathBuf {
    core_fixture(false)
}

fn core_fixture(stock: bool) -> &'static PathBuf {
    static PATCHED_DLL: OnceLock<PathBuf> = OnceLock::new();
    static STOCK_DLL: OnceLock<PathBuf> = OnceLock::new();
    let fixture = if stock { &STOCK_DLL } else { &PATCHED_DLL };
    fixture.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        let source = dir.join("fake_core.c");
        fs::write(&source, include_str!("fixtures/fake_core.c")).unwrap();
        let dll = dir.join("fake_core.dll");
        let mut compiler = std::process::Command::new("cl.exe");
        compiler
            .current_dir(&dir)
            .args(["/nologo", "/utf-8", "/LD", "/W3"]);
        if stock {
            compiler.arg("/DSTOCK_CORE");
        }
        let output = compiler
            .arg(&source)
            .arg(format!("/Fe:{}", dll.display()))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        dll
    })
}
fn core_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap()
}
fn layout(root: &Path, client: &str, library: &Path) -> ResourceLayout {
    let resource = root.join("shared/base/resource");
    let navigation = root.join("shared/navigation");
    fs::create_dir_all(&resource).unwrap();
    fs::create_dir_all(navigation.join("resource")).unwrap();
    fs::write(resource.join("version.json"), b"{}").unwrap();
    fs::write(
        resource.join("tasks.json"),
        b"{\"Shared\":{\"algorithm\":\"JustReturn\"}}",
    )
    .unwrap();
    fs::write(navigation.join("resource/tasks.json"), b"{}").unwrap();
    if !matches!(client, "Official" | "Bilibili") {
        fs::create_dir_all(resource.join("global").join(client).join("resource")).unwrap();
        fs::create_dir_all(
            navigation
                .join("resource/global")
                .join(client)
                .join("resource"),
        )
        .unwrap();
    }
    ResourceLayout {
        core_library: library.into(),
        base_resource: resource,
        navigation_root: navigation,
        client_type: client.into(),
    }
}
fn dummy_library(root: &Path) -> PathBuf {
    let p = root.join("library");
    fs::create_dir(&p).unwrap();
    let dll = p.join("MaaCore.dll");
    fs::write(&dll, b"fixture-not-loaded").unwrap();
    dll
}
fn spec(root: &Path) -> RunSpec {
    spec_for_core(root, false)
}
fn spec_for_core(root: &Path, stock: bool) -> RunSpec {
    RunSpec {
        attempt_id: "native-fixture".into(),
        library: core_fixture(stock).clone(),
        expected_core_version: if stock { "6.23.3" } else { "6.23.3+patches.8" }.into(),
        resources: vec![root.join("not-used")],
        work_dir: root.join("not-used-work"),
        callbacks: root.join("not-used-work/callbacks.jsonl"),
        transport: planner_runtime::device::CoreTransport::mumu12(
            root.join("mumu-not-contacted"),
            1,
        ),
        adb: root.join("adb-not-called.exe"),
        address: "fixture".into(),
        touch_mode: "MiniTouch".into(),
        client_type: "Official".into(),
        tasks: vec![Task {
            name: "Award".into(),
            params: json!({}),
        }],
        core: Default::default(),
        ocr: None,
        instance_options: BTreeMap::new(),
        execution_timeout_seconds: 5,
    }
}
struct Session(bool);
impl SessionProbe for Session {
    fn check(&self, _: &Path, _: u32) -> planner_runtime::Result<()> {
        if self.0 {
            Ok(())
        } else {
            Err(planner_runtime::Error::Runtime("session differs".into()))
        }
    }
}
#[test]
fn immutable_private_overlay_rewrites_frozen_files_preserves_shared_and_load_order() {
    let dir = tempfile::tempdir().unwrap();
    let dll = dummy_library(dir.path());
    let layout = layout(dir.path(), "Official", &dll);
    let mut p = plan(&[(
        "Infrast",
        json!({"filename":"@file:base.json","mode":10000,"plan_index":0,"future_core_option":true}),
    )]);
    p.attachments
        .insert("base.json".into(), Attachment::Json(json!({"plans":[{}]})));
    p.resource_tasks
        .insert("Planner@Test".into(), json!({"algorithm":"JustReturn"}));
    let frozen = AdmittedPlan::freeze(p).unwrap();
    let prepared = materialize(&frozen, dir.path(), "attempt", &layout).unwrap();
    assert_eq!(
        prepared.resources[0],
        layout.base_resource.parent().unwrap()
    );
    assert_eq!(prepared.resources[1], layout.navigation_root);
    assert_eq!(prepared.resources[2], prepared.root.join("task-resources"));
    assert_eq!(
        fs::read(layout.base_resource.join("tasks.json")).unwrap(),
        b"{\"Shared\":{\"algorithm\":\"JustReturn\"}}"
    );
    assert_eq!(
        prepared.tasks[0].core.params["filename"],
        prepared.files["base.json"].to_str().unwrap()
    );
    assert_eq!(prepared.tasks[0].core.params["future_core_option"], true);
    assert!(
        prepared
            .root
            .join("task-resources/resource/tasks/custom.json")
            .is_file()
    );
    assert!(materialize(&frozen, dir.path(), "attempt", &layout).is_err());
    prepared.verify_files().unwrap();
    fs::write(
        prepared
            .root
            .join("task-resources/resource/tasks/custom.json"),
        b"{}",
    )
    .unwrap();
    assert!(prepared.verify_files().is_err());
}
#[test]
fn foreign_resource_order_is_base_global_navigation_global_private() {
    let dir = tempfile::tempdir().unwrap();
    let dll = dummy_library(dir.path());
    let layout = layout(dir.path(), "YoStarEN", &dll);
    let p = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
    let m = materialize(&p, dir.path(), "foreign", &layout).unwrap();
    assert_eq!(
        m.resources,
        vec![
            layout.base_resource.parent().unwrap().to_path_buf(),
            layout.base_resource.join("global/YoStarEN"),
            layout.navigation_root.clone(),
            layout.navigation_root.join("resource/global/YoStarEN"),
            m.root.join("task-resources")
        ]
    );
}
#[test]
fn filenames_hashes_case_aliases_and_shared_roots_are_rejected_before_core() {
    let dir = tempfile::tempdir().unwrap();
    let dll = dummy_library(dir.path());
    let layout = layout(dir.path(), "Official", &dll);
    for name in [
        "../bad.json",
        "C:bad.json",
        "CON.json",
        "folder/file.json",
        "foo.json:stream",
    ] {
        let mut p = plan(&[("Award", json!({}))]);
        p.attachments
            .insert(name.into(), Attachment::Json(json!({})));
        assert!(AdmittedPlan::freeze(p).is_err(), "{name}");
    }
    let mut p = plan(&[("Award", json!({}))]);
    p.attachments
        .insert("A.json".into(), Attachment::Json(json!({})));
    p.attachments
        .insert("a.json".into(), Attachment::Json(json!({})));
    assert!(AdmittedPlan::freeze(p).is_err());
    let mut frozen = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
    frozen.plan.tasks[0]
        .params
        .insert("changed".into(), json!(true));
    assert!(materialize(&frozen, dir.path(), "tampered", &layout).is_err());
    assert!(!dir.path().join("tampered").exists());
    let p = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
    assert!(materialize(&p, &layout.base_resource, "inside-shared", &layout).is_err());
    assert!(materialize(&p, dll.parent().unwrap(), "inside-dll", &layout).is_err());
    let p =
        AdmittedPlan::freeze(plan(&[("Infrast", json!({"filename":"C:\\outside.json"}))])).unwrap();
    assert!(materialize(&p, dir.path(), "late-read", &layout).is_err());
}
#[test]
fn real_png_decoder_and_output_reject_structurally_valid_but_undecodable_payload() {
    let bytes = include_bytes!("fixtures/pixel.png");
    let image = png::decode(bytes).unwrap();
    assert_eq!(image.width(), 1);
    assert!(png::decode(&png::encode(&image).unwrap()).is_ok());
    assert!(png::crop(bytes, [0, 0, 1, 1]).is_ok());
    assert!(png::crop(bytes, [1, 0, 1, 1]).is_err());
    let mut bad = bytes.to_vec();
    bad.truncate(20);
    assert!(png::decode(&bad).is_err());
}
#[test]
fn png_attachment_hash_is_verified_and_only_owned_template_namespace_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let dll = dummy_library(dir.path());
    let layout = layout(dir.path(), "Official", &dll);
    let mut p = plan(&[("Award", json!({}))]);
    let bytes = include_bytes!("fixtures/pixel.png").to_vec();
    let name = format!("image-{}.png", hash(&bytes));
    p.attachments
        .insert(name.clone(), Attachment::Png(bytes.clone()));
    p.resource_images.insert(
        "custom-maa-planner/custom-maa-planner-test.png".into(),
        format!("@file:{name}"),
    );
    let m = materialize(
        &AdmittedPlan::freeze(p.clone()).unwrap(),
        dir.path(),
        "png",
        &layout,
    )
    .unwrap();
    assert_eq!(
        fs::read(m.root.join(
            "task-resources/resource/template/custom-maa-planner/custom-maa-planner-test.png"
        ))
        .unwrap(),
        bytes
    );
    for invalid in ["Planner@Test.png", "../../escape.png"] {
        let mut invalid_plan = p.clone();
        invalid_plan
            .resource_images
            .insert(invalid.into(), format!("@file:{name}"));
        assert!(AdmittedPlan::freeze(invalid_plan).is_err());
    }
    let mut old_shop = commerce_plan();
    old_shop
        .navigation_assets
        .shop_ready
        .push("Planner@ShopReady.png".into());
    let mut stored = m.admitted.clone();
    stored.plan.shop_contexts.push(old_shop);
    stored.plan_sha256 = hash(&serde_json::to_vec(&stored.plan).unwrap());
    assert!(
        stored
            .verify()
            .unwrap_err()
            .to_string()
            .contains("navigation template")
    );
}
#[test]
fn core_options_are_mapped_without_disabling_instance_safety() {
    let mut p = plan(&[("Award", json!({}))]);
    p.options
        .instance_options
        .insert("touch_mode".into(), json!("MumuExtras"));
    p.options
        .instance_options
        .insert("deployment_with_pause".into(), json!(true));
    p.options
        .instance_options
        .insert("kill_adb_on_exit".into(), json!(false));
    let i = instance_options(&p).unwrap();
    assert_eq!(i[&2], "MumuExtras");
    assert_eq!(i[&3], "1");
    assert!(!i.contains_key(&5));
    p.options
        .instance_options
        .insert("kill_adb_on_exit".into(), json!(true));
    assert!(instance_options(&p).is_err());
}

#[test]
fn frozen_gpu_identity_reaches_worker_and_raw_static_options_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut plan = plan(&[("Award", json!({}))]);
    let ocr = Ocr::Gpu(GpuAdapter {
        instance_path: r"PCI\card".into(),
        description: "Example GPU".into(),
    });
    plan.options.ocr = Some(ocr.clone());
    let frozen = AdmittedPlan::freeze(plan.clone()).unwrap();
    let current = materialize(&frozen, dir.path(), "current", &layout)
        .unwrap()
        .apply_to(&spec(dir.path()))
        .unwrap();
    assert_eq!(current.ocr, Some(ocr));
    let mut retired = serde_json::to_value(&current).unwrap();
    retired["static_options"] = json!({"2":"0"});
    assert!(serde_json::from_value::<RunSpec>(retired).is_err());
}
#[test]
fn stored_request_validates_its_frozen_native_parameters_and_digest() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut plan = plan(&[("Award", json!({}))]);
    plan.core = serde_json::from_value(json!({"Copilot":{"support_unit_usage":0}})).unwrap();
    let admitted = AdmittedPlan::freeze(plan).unwrap();
    let prepared = materialize(&admitted, dir.path(), "old", &layout).unwrap();
    let mut persisted = serde_json::to_value(
        planner_execution::request::ExecutorRequest::new(
            &spec(dir.path()),
            prepared,
            Default::default(),
        )
        .unwrap(),
    )
    .unwrap();
    let restored: planner_execution::request::ExecutorRequest =
        serde_json::from_value(persisted.clone()).unwrap();
    restored.validate().unwrap();
    persisted["spec"]["core"] = json!({"Copilot":{"support_unit_usage":1}});
    let mismatched: planner_execution::request::ExecutorRequest =
        serde_json::from_value(persisted).unwrap();
    assert!(mismatched.validate().is_err());
}

#[test]
fn native_dll_executes_static_tasks_in_one_connection_and_maps_actual_ids() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut plan = plan(&[
        ("Award", json!({"unrecognized_core_option":17})),
        ("Mall", json!({"credit_fight":true})),
        ("Fight", json!({"stage":"1-7","times":1})),
    ]);
    plan.core = serde_json::from_value(json!({
        "Award": {"unrecognized_core_option": 0, "mail": false},
        "Mall": {"credit_fight": false, "buy_first": []},
        "Fight": {"stage": "OF-1"}
    }))
    .unwrap();
    plan.options.ocr = Some(Ocr::Cpu {});
    let p = AdmittedPlan::freeze(plan).unwrap();
    let m = materialize(&p, dir.path(), "ordinary", &layout).unwrap();
    let mut core = DynamicCore::load(fixture()).unwrap();
    let mut base = spec(dir.path());
    base.address = "shop_preparation".into(); // The fixture emits a Fight settlement for this scenario.
    let o = execute_static(&mut core, &m, &base, &Session(true), &Cancellation::new()).unwrap();
    assert_eq!(o.status, ExecutionStatus::Finished);
    assert!(
        o.businesses
            .iter()
            .all(|b| b.status == BusinessStatus::Succeeded)
    );
    assert_eq!(o.businesses[0].task_ids, [1]);
    assert_eq!(o.businesses[1].task_ids, [2]);
    let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
    assert!(trace.contains("static:1=1"));
    assert_eq!(
        trace.lines().filter(|l| l.starts_with("connect:")).count(),
        1
    );
    assert_eq!(
        trace.lines().filter(|l| l.starts_with("create:")).count(),
        1
    );
    let appended: Vec<Value> = trace
        .lines()
        .filter_map(|l| l.strip_prefix("append:"))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(
        appended,
        [
            json!({"unrecognized_core_option":0,"mail":false}),
            json!({"credit_fight":false,"buy_first":[]}),
            json!({"stage":"OF-1","times":1})
        ]
    );
    assert!(trace.contains("instance:5=0"));
    assert_eq!(
        trace
            .lines()
            .filter_map(|l| l.strip_prefix("resource:"))
            .collect::<Vec<_>>(),
        m.resources
            .iter()
            .map(|p| p.to_str().unwrap())
            .collect::<Vec<_>>()
    );
    assert!(o.ledger.is_empty());
}
#[test]
fn native_dll_explicit_failure_continues_independent_tasks_but_disconnect_stops_round() {
    let _lock = core_lock();
    for (case, count, status) in [
        ("failed", 2, ExecutionStatus::Failed),
        ("disconnect", 1, ExecutionStatus::Disconnected),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let p = AdmittedPlan::freeze(plan(&[
            ("Award", json!({"fixture_case":case})),
            ("Mall", json!({})),
        ]))
        .unwrap();
        let m = materialize(&p, dir.path(), "case", &layout).unwrap();
        let mut core = DynamicCore::load(fixture()).unwrap();
        let o = execute_static(
            &mut core,
            &m,
            &spec(dir.path()),
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(o.status, status);
        let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
        assert_eq!(
            trace.lines().filter(|l| l.starts_with("append:")).count(),
            count
        );
        if case == "failed" {
            assert_eq!(o.businesses[0].status, BusinessStatus::Failed);
            assert_eq!(o.businesses[1].status, BusinessStatus::Succeeded);
        } else {
            assert_eq!(o.businesses[0].status, BusinessStatus::Unknown);
            assert_eq!(o.businesses[1].status, BusinessStatus::Queued);
        }
    }
}
#[test]
fn native_dll_no_terminal_or_api_error_retains_unknown_work_without_synthetic_success() {
    let _lock = core_lock();
    for case in ["no_terminal", "start_error", "malformed"] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let p = AdmittedPlan::freeze(plan(&[("Award", json!({"fixture_case":case}))])).unwrap();
        let m = materialize(&p, dir.path(), "unknown", &layout).unwrap();
        let mut core = DynamicCore::load(fixture()).unwrap();
        let o = execute_static(
            &mut core,
            &m,
            &spec(dir.path()),
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(o.status, ExecutionStatus::RecoveryRequired);
        assert_eq!(o.businesses[0].task_ids, [1]);
        assert_eq!(o.businesses[0].status, BusinessStatus::Unknown);
        assert!(o.interrupted_businesses.contains(&"task:0".into()));
        assert!(
            !fs::read_to_string(m.root.join("callbacks.jsonl"))
                .unwrap()
                .is_empty()
        );
        assert!(o.ledger.is_empty());
    }
}
#[test]
fn native_dll_timeout_and_cancel_keep_evidence_and_never_touch_mumu_lifecycle() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = AdmittedPlan::freeze(plan(&[("Award", json!({"fixture_case":"slow"}))])).unwrap();
    let m = materialize(&p, dir.path(), "timeout", &layout).unwrap();
    let mut base = spec(dir.path());
    base.execution_timeout_seconds = 1;
    let mut core = DynamicCore::load(fixture()).unwrap();
    let o = execute_static(&mut core, &m, &base, &Session(true), &Cancellation::new()).unwrap();
    assert_eq!(o.status, ExecutionStatus::TimedOut);
    assert_eq!(o.businesses[0].status, BusinessStatus::Unknown);
    assert!(o.interrupted_businesses.contains(&"task:0".into()));
    let m = materialize(&p, dir.path(), "cancel", &layout).unwrap();
    let cancel = Cancellation::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                if fs::read_to_string(m.root.join("core-fixture-trace.txt"))
                    .is_ok_and(|t| t.contains("append:"))
                {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "slow fixture was never appended"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            cancel.cancel();
        });
        let mut core = DynamicCore::load(fixture()).unwrap();
        let o = execute_static(&mut core, &m, &spec(dir.path()), &Session(true), &cancel).unwrap();
        assert_eq!(o.status, ExecutionStatus::Cancelled);
        assert_eq!(o.businesses[0].status, BusinessStatus::Unknown);
        assert_eq!(o.businesses[0].task_ids, [1]);
    });
}
#[test]
fn dynamic_stages_are_explicitly_refused_not_flattened_into_success() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut p = plan(&[("Award", json!({}))]);
    let c: planner_planning::catalog::GameCatalog =
        serde_json::from_str(include_str!("fixtures/clearance-catalog.json")).unwrap();
    let mut a: Value = serde_json::from_str(include_str!("fixtures/activity.json")).unwrap();
    a["side_stories"][0]["stages"] = json!([]);
    let a: planner_planning::activity::ActivityData = serde_json::from_value(a).unwrap();
    p.clearance = Some(
        planner_planning::clearance::prepare_clearance(&[], &c, &a, 2000, Some("event"))
            .unwrap()
            .plan,
    );
    let m = materialize(
        &AdmittedPlan::freeze(p).unwrap(),
        dir.path(),
        "dynamic",
        &layout,
    )
    .unwrap();
    let mut core = DynamicCore::load(fixture()).unwrap();
    assert!(
        execute_static(
            &mut core,
            &m,
            &spec(dir.path()),
            &Session(true),
            &Cancellation::new()
        )
        .unwrap_err()
        .to_string()
        .contains("dynamic execution controller")
    );
    assert!(!m.root.join("core-fixture-trace.txt").exists());
}
#[test]
fn annihilation_materialization_preserves_native_fight_and_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    for (i, stage) in [
        "Annihilation",
        "Chernobog@Annihilation",
        "LungmenOutskirts@Annihilation",
        "LungmenDowntown@Annihilation",
    ]
    .iter()
    .enumerate()
    {
        let params = json!({"stage":stage,"times":5,"medicine":0,"stone":0,"expiring_medicine":0});
        let admitted = AdmittedPlan::freeze(plan(&[("Fight", params.clone())])).unwrap();
        let materialized =
            materialize(&admitted, dir.path(), &format!("native-{i}"), &layout).unwrap();
        assert_eq!(materialized.tasks[0].core.name, "Fight");
        assert_eq!(
            serde_json::to_value(&materialized.tasks[0].core.params).unwrap(),
            params
        );
        assert!(matches!(
            planner_execution::runner::goal_for(&materialized, 0).unwrap(),
            planner_execution::evidence::TaskGoal::Annihilation { .. }
        ));
        let overlay: Value = serde_json::from_slice(
            &fs::read(
                materialized
                    .resources
                    .last()
                    .unwrap()
                    .join("resource/tasks/custom.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(
            !overlay
                .as_object()
                .unwrap()
                .keys()
                .any(|name| name.starts_with("Planner@Annihilation"))
        );
    }
}

fn quote_ps(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "''"))
}
#[test]
fn private_acl_is_protected_and_directory_reparse_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let dll = dummy_library(dir.path());
    let layout = layout(dir.path(), "Official", &dll);
    let frozen = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
    let m = materialize(&frozen, dir.path(), "private-acl", &layout).unwrap();
    let command = format!(
        "$acl=Get-Acl -LiteralPath {}; if(-not $acl.AreAccessRulesProtected){{throw 'ACL inheritance must be protected'}}; if($acl.Access | Where-Object {{$_.IdentityReference -match 'Everyone|Users$|Authenticated Users'}}){{throw 'broad ACL grant'}}",
        quote_ps(&m.root)
    );
    let output = std::process::Command::new("powershell.exe")
        .args(["-Command", &command])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();
    let link = dir.path().join("parent-link");
    let definition = r#"using System.Runtime.InteropServices; public static class NativeLinks { [DllImport("kernel32.dll",CharSet=CharSet.Unicode,SetLastError=true)] [return:MarshalAs(UnmanagedType.I1)] public static extern bool CreateSymbolicLink(string source,string dest,uint flags); }"#;
    let setup =
        format!("if(-not ('NativeLinks' -as [type])){{Add-Type -TypeDefinition '{definition}'}}; ");
    let command = setup
        + &format!(
            "if(-not [NativeLinks]::CreateSymbolicLink({},{},3)){{throw 'NativeLinks directory link failed'}}",
            quote_ps(&link),
            quote_ps(&target)
        );
    let output = std::process::Command::new("powershell.exe")
        .args(["-Command", &command])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(materialize(&frozen, &link, "must-not-write", &layout).is_err());
    assert!(!target.join("must-not-write").exists());
    fs::remove_dir(&link).unwrap();
    assert!(target.is_dir());
}
#[test]
fn native_pre_cancelled_attempt_never_appends_or_reports_replayed_success() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let frozen = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
    let m = materialize(&frozen, dir.path(), "pre-cancelled", &layout).unwrap();
    let mut core = DynamicCore::load(fixture()).unwrap();
    let o = execute_static(&mut core, &m, &spec(dir.path()), &Session(true), &{
        let cancel = Cancellation::new();
        cancel.cancel();
        cancel
    })
    .unwrap();
    assert_eq!(o.status, ExecutionStatus::Cancelled);
    assert_eq!(o.businesses[0].status, BusinessStatus::Cancelled);
    assert!(o.businesses[0].task_ids.is_empty());
    assert!(o.ledger.is_empty());
    assert!(
        !fs::read_to_string(m.root.join("core-fixture-trace.txt"))
            .unwrap()
            .contains("append:")
    );
}

#[test]
fn dynamic_session_keeps_one_handle_across_stages_and_retains_start_failure_id() {
    struct AdmissionOnly(AtomicBool);
    impl SessionProbe for AdmissionOnly {
        fn check(&self, _: &Path, _: u32) -> planner_runtime::Result<()> {
            assert!(
                !self.0.swap(true, Ordering::SeqCst),
                "repeated session scan"
            );
            Ok(())
        }
    }
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = AdmittedPlan::freeze(plan(&[("Award", json!({})), ("Mall", json!({}))])).unwrap();
    let m = materialize(&p, dir.path(), "dynamic", &layout).unwrap();
    let spec = m.apply_to(&spec(dir.path())).unwrap();
    let cancel = Cancellation::new();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let mut session = planner_runtime::core::DynamicSession::connect(
        &mut api,
        &spec,
        &AdmissionOnly(AtomicBool::new(false)),
        &cancel,
    )
    .unwrap();
    assert_eq!(session.run_task(&spec.tasks[0]).unwrap(), 1);
    session.load_resource(m.resources.last().unwrap()).unwrap();
    assert_eq!(session.run_task(&spec.tasks[1]).unwrap(), 2);
    assert!(session.image_png(1).is_err());
    planner_execution::png::decode(&session.image_png(1024).unwrap()).unwrap();
    assert!(
        session
            .run_task(&Task {
                name: "Award".into(),
                params: json!({"fixture_case":"start_error"})
            })
            .is_err()
    );
    assert_eq!(session.task_ids(), [1, 2, 3]);
    let report = session
        .finish(planner_runtime::core::TransportOutcome::CoreError)
        .unwrap();
    assert_eq!(report.task_ids, [1, 2, 3]);
    let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
    assert_eq!(
        trace.lines().filter(|l| l.starts_with("connect:")).count(),
        1
    );
    assert_eq!(trace.lines().filter(|l| *l == "create:once").count(), 1);
    assert_eq!(trace.lines().filter(|l| *l == "destroy:once").count(), 1);
}

#[test]
fn processing_uses_skland_stock_and_crafts_receipted_batches_with_mood_backoff() {
    use planner_planning::processing::{ProcessingOperator, ProcessingPhase, Recipe, Tier};
    let _lock = core_lock();
    for scenario in [
        "processing_normal",
        "processing_batch_backoff",
        "processing_low_mood",
        "processing_zero_low_mood",
        "processing_zero_quantity",
        "processing_missing",
        "processing_empty_probe",
        "processing_out_of_order",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut p = plan(&[("Award", json!({}))]);
        p.attachments.insert(
            "operator.json".into(),
            Attachment::Json(json!({"plans":[]})),
        );
        let p = AdmittedPlan::freeze(p).unwrap();
        let m = materialize(&p, dir.path(), "processing", &layout).unwrap();
        let mut spec = m.apply_to(&spec(dir.path())).unwrap();
        spec.address = scenario.into();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let cancel = Cancellation::new();
        let mut driver = planner_execution::driver::Driver::connect(
            &mut api,
            &spec,
            &m,
            &Session(true),
            &cancel,
        )
        .unwrap();
        let mut stock = BTreeMap::from([("4001".into(), 100)]);
        if scenario != "processing_missing" {
            stock.insert("in".into(), 3);
        }
        let mut phase = ProcessingPhase {
            catalog_commit: "a".repeat(40),
            recipes: vec![Recipe {
                item_id: "out".into(),
                name: "材料".into(),
                target: 2,
                tier: Tier::T4,
                formula_id: "f".into(),
                costs: BTreeMap::from([("in".into(), 1), ("4001".into(), 10)]),
            }],
            stock,
            before_task: 0,
            navigation: "Planner@Processing0".into(),
            operators: vec![ProcessingOperator {
                name: "工人".into(),
                filename: "@file:operator.json".into(),
                allowed_items: vec!["out".into()],
            }],
            nine_colored_deer: None,
        };
        if scenario == "processing_zero_quantity" {
            phase.operators.push(ProcessingOperator {
                name: "下一位干员".into(),
                ..phase.operators[0].clone()
            });
        }
        let result =
            planner_execution::processing::execute(&mut driver, &phase, &m.files, "task:0");
        if matches!(
            scenario,
            "processing_empty_probe" | "processing_out_of_order"
        ) {
            assert!(result.is_err());
        } else {
            let report = result.unwrap();
            if scenario == "processing_missing" {
                assert!(!report.stock.contains_key("out"));
                assert_eq!(report.results[0].outcome, "no_allowed_deficit");
            } else if scenario == "processing_batch_backoff" {
                assert_eq!(report.stock["out"], 1);
                assert_eq!(report.stock["in"], 2);
                assert_eq!(report.stock["4001"], 90);
                assert_eq!(report.results.len(), 2);
                assert_eq!(report.results[0].outcome, "completed");
                assert_eq!(report.results[0].quantity, Some(1));
                assert_eq!(report.results[1].outcome, "low_mood");
            } else if scenario.ends_with("low_mood") {
                assert!(!report.stock.contains_key("out"));
                assert_eq!(report.results[0].outcome, "low_mood");
            } else if scenario == "processing_zero_quantity" {
                assert_eq!(report.stock, phase.stock);
                assert_eq!(report.results.len(), 2);
                for (result, operator) in report.results.iter().zip(&phase.operators) {
                    assert_eq!(result.operator, operator.name);
                    assert_eq!(result.item_id.as_deref(), Some("out"));
                    assert_eq!(result.outcome, "zero_quantity");
                }
            } else {
                assert_eq!(report.stock["out"], 2);
                assert_eq!(report.stock["in"], 1);
                assert_eq!(report.stock["4001"], 80);
                assert_eq!(report.results.len(), 1);
                assert_eq!(report.results[0].outcome, "completed");
                assert_eq!(report.results[0].quantity, Some(2));
            }
        }
        let (_, reducer) = driver
            .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
            .unwrap();
        let outcome = reducer.finish("fixture", ExecutionStatus::Finished, None, vec![]);
        let crafted: u64 = outcome
            .ledger
            .iter()
            .filter_map(|e| match e {
                LedgerEvent::Processed { quantity, .. } => Some(*quantity),
                _ => None,
            })
            .sum();
        assert_eq!(
            crafted,
            match scenario {
                "processing_normal" => 2,
                "processing_batch_backoff" => 1,
                _ => 0,
            }
        );
        let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
        assert!(!trace.lines().any(|line| line == "task:Depot"));
        let starts = trace
            .lines()
            .filter(|line| line.starts_with("append:") && line.contains("Processing0@Start"))
            .count();
        assert_eq!(
            starts,
            match scenario {
                "processing_normal" | "processing_batch_backoff" | "processing_out_of_order" => 1,
                _ => 0,
            }
        );
        assert_eq!(
            trace.lines().filter(|l| l.starts_with("connect:")).count(),
            1
        );
    }
}

fn raid_image(template: &[u8]) -> Vec<u8> {
    let mut image = image::DynamicImage::ImageRgb8(image::RgbImage::new(1280, 720));
    let badge = planner_execution::png::decode(template).unwrap();
    let [x, y, _, _] = planner_execution::raid::BADGE_ROI;
    image::imageops::overlay(&mut image, &badge, i64::from(x), i64::from(y));
    planner_execution::png::encode(&image).unwrap()
}
fn incomplete_raid_image(root: &Path) {
    fs::write(
        root.join("raid-image.png"),
        raid_image(include_bytes!(
            "../assets/custom-maa-planner/raid-incomplete.png"
        )),
    )
    .unwrap();
}
#[test]
fn dynamic_clearance_reuses_formation_and_uses_the_admitted_core_tier() {
    use planner_planning::{
        clearance::{ClearancePlan, ClearanceTarget, TargetKind},
        copilot::CopilotTarget,
    };
    let _lock = core_lock();
    for scenario in [
        "clearance_normal",
        "clearance_defeat",
        "clearance_always_defeat",
        "clearance_nonperfect",
        "clearance_stock_defeat",
        "clearance_stock_always_defeat",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let stock = scenario.contains("stock");
        let library = core_fixture(stock);
        let layout = layout(dir.path(), "Official", library);
        let mut p = plan(&[("Fight", json!({}))]);
        if scenario == "clearance_normal" {
            p.core =
                serde_json::from_value(json!({"Copilot":{"ignore_requirements":false}})).unwrap();
        }
        p.attachments.insert(
            "script.json".into(),
            Attachment::Json(json!({"stage_name":"stage_x","actions":[]})),
        );
        let p = AdmittedPlan::freeze(p).unwrap();
        let m = materialize(&p, dir.path(), "clearance", &layout).unwrap();
        incomplete_raid_image(&m.root);
        let mut spec = m.apply_to(&spec_for_core(dir.path(), stock)).unwrap();
        spec.address = scenario.into();
        let targets = [false, true]
            .into_iter()
            .map(|raid| ClearanceTarget {
                target: CopilotTarget {
                    script_id: 1,
                    stage_id: "stage_x".into(),
                    code: "EX-1".into(),
                    is_raid: raid,
                    game_stage_id: if raid { "stage_x#f#" } else { "stage_x" }.into(),
                },
                filename: Some("@file:script.json".into()),
                script_stage_id: "stage_x".into(),
                navigation: "Planner@Clearance0".into(),
                zone_id: "zone".into(),
                kind: TargetKind::Battle,
                prerequisites: vec![],
                formation_group: Some("same-team".into()),
            })
            .collect();
        let clearance = ClearancePlan {
            activity_id: "activity".into(),
            activity_name: "活动".into(),
            targets,
            completed: Default::default(),
            required: vec![("stage_x".into(), false), ("stage_x".into(), true)],
            catalog_complete: true,
            catalog_commit: "a".repeat(40),
            available_from: 0,
            available_until: i64::MAX,
            selection: vec![],
            missing_copilots: vec![],
            before_task: Some(0),
            reopen_operators: None,
            reopen_proxy_medicine: None,
            operator_roster: None,
        };
        let mut api = DynamicCore::load(library).unwrap();
        let cancel = Cancellation::new();
        let mut driver = planner_execution::driver::Driver::connect(
            &mut api,
            &spec,
            &m,
            &Session(true),
            &cancel,
        )
        .unwrap();
        let report =
            planner_execution::clearance::execute(&mut driver, &clearance, &m.files, &m.tasks[0])
                .unwrap();
        let failure = if scenario.ends_with("nonperfect") {
            Some("copilot_non_perfect_victory")
        } else if scenario.contains("always") {
            Some(if stock {
                "three_consecutive_defeats"
            } else {
                "explicit_battle_defeat"
            })
        } else {
            None
        };
        assert_eq!(report.stopped_reason.as_deref(), failure);
        assert_eq!(
            report.completed.len(),
            if failure.is_some() { 0 } else { 2 }
        );
        assert_eq!(
            report.targets[0].defeats,
            if scenario.contains("always") {
                if stock { 3 } else { 4 }
            } else if scenario.ends_with("defeat") {
                if stock { 2 } else { 3 }
            } else {
                0
            }
        );
        if scenario.ends_with("nonperfect") {
            let copilot = report.targets[0].copilot.as_ref().unwrap();
            assert_eq!(copilot.attempts[0]["stars"], 2);
        }
        let (_, reducer) = driver
            .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
            .unwrap();
        assert_eq!(
            reducer
                .finish("fixture", ExecutionStatus::Finished, None, vec![])
                .ledger
                .len(),
            if failure.is_some() { 0 } else { 2 }
        );
        let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
        assert_eq!(
            trace.lines().filter(|l| l.starts_with("connect:")).count(),
            1
        );
        let copilot_params: Vec<Value> = trace
            .lines()
            .filter_map(|line| line.strip_prefix("append:"))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|params| params.get("copilot_list").is_some())
            .collect();
        assert!(!copilot_params.is_empty());
        if stock {
            assert!(
                copilot_params
                    .iter()
                    .all(|params| params.get("auto_restart").is_none())
            );
        } else {
            assert_eq!(copilot_params.len(), if failure.is_some() { 1 } else { 2 });
            assert!(!trace.contains("@NonPerfect"));
            assert!(
                copilot_params
                    .iter()
                    .all(|params| params["auto_restart"] == true
                        && params["auto_restart_times"] == 3
                        && params["wait_for_result"] == true)
            );
        }
        assert!(
            copilot_params
                .iter()
                .all(|params| params.get("ignore_requirements")
                    == (scenario == "clearance_normal").then_some(&json!(false))
                    && params.get("support_unit_usage").is_none()
                    && params["use_sanity_potion"] == true)
        );
        if scenario == "clearance_normal" {
            assert_eq!(copilot_params[0]["formation"], true);
            assert!(copilot_params[1].get("formation").is_none());
        }
    }
}

#[test]
fn processing_icons_are_derived_from_pinned_resources_in_private_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", &dummy_library(dir.path()));
    fs::create_dir_all(layout.base_resource.join("template/items")).unwrap();
    let image = image::DynamicImage::ImageRgb8(image::RgbImage::new(5, 5));
    fs::write(
        layout.base_resource.join("template/items/out.png"),
        planner_execution::png::encode(&image).unwrap(),
    )
    .unwrap();
    let mut p = plan(&[("Infrast", json!({}))]);
    let phase = serde_json::from_value(json!({"catalog_commit":"a".repeat(40),"recipes":[{"item_id":"out","name":"material","target":1,"tier":"T4","formula_id":"f","costs":{"in":1}}],"stock":{},"before_task":0,"navigation":"Planner@Processing0","operators":[]})).unwrap();
    p.resource_tasks
        .extend(planner_planning::processing::processing_nodes(&phase).unwrap());
    p.processing.push(phase);
    let frozen = AdmittedPlan::freeze(p).unwrap();
    let name = "custom-maa-planner/custom-maa-planner-processing-material-out.png";
    assert_eq!(
        frozen.plan.resource_tasks["Planner@Processing0@Material0"]["template"],
        name
    );
    let m = materialize(&frozen, dir.path(), "icons", &layout).unwrap();
    let target = m.root.join("task-resources/resource/template").join(name);
    let decoded = planner_execution::png::decode(&fs::read(&target).unwrap()).unwrap();
    assert_eq!(decoded.width(), 6);
    assert!(m.artifact_sha256.contains_key(&target));
    fs::write(target, b"tampered").unwrap();
    assert!(m.verify_files().is_err());

    for template in [
        "Planner@ProcessingMaterial-out.png",
        "custom-maa-planner/custom-maa-planner-other.png",
    ] {
        let mut stale = frozen.clone();
        stale
            .plan
            .resource_tasks
            .get_mut("Planner@Processing0@Material0")
            .unwrap()["template"] = template.into();
        stale.plan_sha256 = hash(&serde_json::to_vec(&stale.plan).unwrap());
        let stored: AdmittedPlan =
            serde_json::from_slice(&serde_json::to_vec(&stale).unwrap()).unwrap();
        let error = materialize(&stored, dir.path(), "obsolete", &layout).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("invalid frozen processing template"),
            "{error}"
        );
        assert!(!dir.path().join("obsolete").exists());
    }
}

fn commerce_plan() -> planner_planning::shop::ShopPlan {
    let catalog = serde_json::from_str(include_str!("fixtures/clearance-catalog.json")).unwrap();
    let activity = serde_json::from_str(include_str!("fixtures/activity.json")).unwrap();
    let mut p =
        planner_planning::shop::prepare_shops(&catalog, &activity, 2000, &Default::default(), &[])
            .unwrap()
            .remove(0);
    p.completed = p.required.iter().cloned().collect();
    p.available_from = 0;
    p.available_until = i64::MAX;
    p.all_regions_from = 0;
    p.all_regions_until = i64::MAX;
    p
}

fn reopen_clearance() -> planner_planning::clearance::PreparedClearance {
    use planner_planning::{activity::ActivityData, catalog::GameCatalog};
    let mut catalog: GameCatalog =
        serde_json::from_str(include_str!("fixtures/clearance-catalog.json")).unwrap();
    for (id, code) in [("main_01", "EV-1"), ("main_02", "EV-2")] {
        catalog.stage_table["stages"][id] = json!({
            "stageId":id,"code":code,"zoneId":"zone","difficulty":"NORMAL","hardStagedId":null
        });
    }
    catalog.stage_table["stages"]["act_02"]["code"] = json!("EV-EX-8");
    let stories: ActivityData =
        serde_json::from_str(include_str!("fixtures/activity.json")).unwrap();
    let mut clearance = planner_planning::clearance::prepare_reopen(
        &catalog,
        &stories.side_stories[0],
        "event",
        &Default::default(),
        &std::collections::BTreeSet::from(["fixture operator".into()]),
        2000,
    )
    .unwrap();
    clearance.plan.available_from = 0;
    clearance.plan.available_until = i64::MAX;
    clearance
}

#[test]
fn reopen_proxies_once_and_looks_up_only_the_missing_proxy_and_raid() {
    use planner_planning::copilot::Script;
    let _lock = core_lock();
    for scenario in [
        "reopen_clearance_normal",
        "reopen_clearance_white_normal",
        "reopen_clearance_wrong_stage",
        "reopen_clearance_no_sanity",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let clearance = reopen_clearance();
        let fight = match scenario {
            "reopen_clearance_white_normal" => json!({
                "stage": "1-7", "times": 8, "series": 6, "drops": {"4006": 7},
                "medicine": 2, "medicine_expire_days": 5, "stone": 3,
            }),
            "reopen_clearance_wrong_stage" => json!({"stage": "1-7", "expiring_medicine": 1}),
            _ => json!({"stage": "1-7", "medicine": 0, "medicine_expire_days": 2}),
        };
        let mut farm = fight.clone();
        let mut native = json!({});
        for key in ["medicine_expire_days", "expiring_medicine"] {
            if let Some(value) = farm.as_object_mut().unwrap().remove(key) {
                native[key] = value;
            }
        }
        let mut p = plan(&[("Fight", farm)]);
        let configured = scenario == "reopen_clearance_normal";
        if configured {
            native["series"] = json!(0);
            native["times"] = json!(2);
            native["future_flag"] = json!(false);
        }
        let mut overrides = json!({"Fight":native});
        if configured {
            overrides["Copilot"] = json!({"use_sanity_potion":false,"future_entries":[]});
        }
        p.core = serde_json::from_value(overrides).unwrap();
        p.resource_tasks = clearance.resource_tasks;
        let m = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            "reopen-proxy",
            &layout,
        )
        .unwrap();
        fs::write(
            m.root.join("raid-image.png"),
            raid_image(include_bytes!(
                "../assets/custom-maa-planner/raid-completed.png"
            )),
        )
        .unwrap();
        let mut spec = m.apply_to(&spec(dir.path())).unwrap();
        spec.address = scenario.into();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let cancel = Cancellation::new();
        let ready = scenario.ends_with("normal");
        let lookups = std::cell::Cell::new(0);
        let answer = |request, _, _: &planner_runtime::core::DynamicSession<'_>| {
            let planner_execution::worker::Query::Reopen(query) = request else {
                panic!("unexpected executor query");
            };
            let index = lookups.get() + 1;
            assert!(ready);
            assert_eq!(query.index, index);
            assert_eq!(query.attempt_id, spec.attempt_id);
            let (stage, raid) = [("main_02", false), ("act_02", true)][index - 1];
            assert_eq!(query.stage_id, stage);
            assert_eq!(query.raid, raid);
            lookups.set(index);
            Ok(planner_execution::worker::Reply::Reopen {
                script: Some((
                    Script {
                        id: index as u64,
                        document: json!({"stage_name":stage,"difficulty":if raid { 2 } else { 1 },
                        "actions":[],"opers":[{"name":"fixture operator"}]}),
                    },
                    0,
                )),
            })
        };
        let mut driver = planner_execution::driver::Driver::connect(
            &mut api,
            &spec,
            &m,
            &Session(true),
            &cancel,
        )
        .unwrap();
        driver.set_controller(&answer);
        let result = planner_execution::clearance::execute(
            &mut driver,
            &clearance.plan,
            &m.files,
            &m.tasks[0],
        )
        .unwrap();
        assert_eq!(lookups.get(), if ready { 2 } else { 0 });
        let (_, reducer) = driver
            .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
            .unwrap();
        let outcome = reducer.finish("fixture", ExecutionStatus::Finished, None, vec![]);
        let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
        let tasks: Vec<Value> = trace
            .lines()
            .filter_map(|line| line.strip_prefix("append:"))
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .collect();
        let proxies: Vec<_> = tasks.iter().filter(|p| p.get("times").is_some()).collect();
        assert_eq!(proxies.len(), 1);
        let proxy = proxies[0];
        for key in ["medicine", "medicine_expire_days", "expiring_medicine"] {
            assert_eq!(proxy.get(key), fight.get(key), "{scenario}: {key}");
        }
        assert!(proxy.get("stage").is_none());
        assert!(proxy.get("stone").is_none());
        assert_eq!(proxy["times"], if configured { 2 } else { 1 });
        if configured {
            assert_eq!(proxy["future_flag"], false);
        }
        assert_eq!(proxy.get("series"), configured.then_some(&json!(0)));
        assert!(proxy.get("drops").is_none());
        if ready {
            assert!(result.stopped_reason.is_none());
            assert_eq!(result.completed.len(), 3);
            let copilot: Vec<_> = tasks
                .iter()
                .filter(|p| p.get("copilot_list").is_some())
                .collect();
            assert_eq!(copilot.len(), 2);
            assert!(
                copilot
                    .iter()
                    .all(|p| p["use_sanity_potion"] == !configured)
            );
            if configured {
                assert!(copilot.iter().all(|p| p["future_entries"] == json!([])));
            }
            assert!(
                !trace.contains("Planner@Raid"),
                "rerun repeats must not inspect historical raid badges"
            );
            assert!(matches!(&outcome.ledger[..], [
                LedgerEvent::ReopenStageCompleted { is_raid: false, .. },
                LedgerEvent::ProxyStageCleared { stage_id: proxy, .. },
                LedgerEvent::ReopenStageCompleted { is_raid: false, .. },
                LedgerEvent::StageCleared { stage_id: fallback, is_raid: false, .. },
                LedgerEvent::ReopenStageCompleted { is_raid: true, .. },
                LedgerEvent::StageCleared { stage_id: raid, is_raid: true, .. },
            ] if proxy == "main_01" && fallback == "main_02" && raid == "act_02"));
        } else {
            assert_eq!(result.targets.len(), 1);
            let target = &result.targets[0];
            assert_eq!(target.stage, ("main_01".into(), false));
            assert_eq!(Some(&target.outcome), result.stopped_reason.as_ref());
            assert!(!target.evidence.is_empty());
            assert_eq!(
                result.stopped_reason.as_deref(),
                Some(if scenario.ends_with("no_sanity") {
                    "reopen_insufficient_sanity"
                } else {
                    "battle_unknown"
                })
            );
            assert!(outcome.ledger.is_empty());
        }
    }
}

#[test]
fn controller_error_after_a_verified_reopen_stage_keeps_only_that_stage_complete() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut clearance = reopen_clearance();
    clearance.plan.before_task = Some(0);
    let mut p = plan(&[("Fight", json!({"stage":"1-7"})), ("Award", json!({}))]);
    p.tasks[0].task_type = "Clearance".into();
    p.tasks[0].params.clear();
    p.resource_tasks = clearance.resource_tasks;
    p.clearance = Some(clearance.plan);
    let m = materialize(
        &AdmittedPlan::freeze(p).unwrap(),
        dir.path(),
        "interrupted-reopen",
        &layout,
    )
    .unwrap();
    let mut base = spec(dir.path());
    base.address = "reopen_clearance_normal".into();
    let request =
        planner_execution::request::ExecutorRequest::new(&base, m, Default::default()).unwrap();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, _) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(outcome.status, ExecutionStatus::RecoveryRequired);
    assert!(
        outcome
            .reason
            .as_deref()
            .unwrap()
            .contains("controller unavailable")
    );
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Unknown);
    assert_eq!(
        outcome.businesses[0].reason,
        "interrupted_before_business_finished"
    );
    assert!(!outcome.businesses[0].evidence.is_empty());
    assert_eq!(outcome.businesses[1].status, BusinessStatus::Queued);
    assert!(outcome.businesses[1].task_ids.is_empty());
    assert!(
        matches!(&outcome.ledger[..], [LedgerEvent::ReopenStageCompleted {stage_id,..}, LedgerEvent::ProxyStageCleared{..}] if stage_id=="main_01")
    );
}
#[test]
fn reopen_claims_then_shops_after_each_fight_until_the_store_is_empty() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut shop = commerce_plan();
    shop.key = "SSReopen".into();
    shop.navigation_status = planner_planning::shop::NavigationStatus::Disabled;
    shop.mission_page_source.mission_ids.push("mission".into());
    let marker = planner_planning::rewards::RewardMarker {
        activity_id: shop.activity_id.clone(),
        navigation: "Planner@Rewards0".into(),
        available_from: shop.available_from,
        available_until: shop.available_until,
        navigation_revision: shop.navigation_revision.clone(),
        page_source: shop.mission_page_source.clone(),
        claim_roi_key: planner_planning::rewards::reward_roi_key(&shop),
    };
    let reward_params = json!({"task_names":["Planner@Rewards0@ToHome"],"activity_reward":marker});
    let mut p = plan(&[
        ("Fight", json!({"stage":"1-7"})),
        ("Fight", json!({"stage":"1-7"})),
        ("Fight", json!({"stage":"1-7"})),
        ("Custom", reward_params.clone()),
    ]);
    let reward_id = format!("reward:{}", shop.activity_id);
    p.tasks[3].business_id.clone_from(&reward_id);
    p.businesses[3].id = reward_id;
    p.businesses[3].kind = daily::BusinessKind::Reward {
        fight_task_index: None,
        activity_id: shop.activity_id.clone(),
    };
    for after_task in 0..3 {
        p.shops.push(planner_planning::shop::ShopPhase {
            plan: shop.clone(),
            after_task,
            navigation: format!("Planner@Shop{after_task}"),
            purchase_params: json!({"task_names":["SS@Store@Begin"],"params":{"event_shop":{"blacklist":[]}}}),
            blocked_reason: None,
            requires_live_eligibility: true,
            after_fight_reward: Some(planner_planning::rewards::RewardTask {
                name: "复刻活动领奖".into(),
                task_type: "Custom".into(),
                params: reward_params.clone(),
                marker: marker.clone(),
            }),
        });
    }
    p.shop_contexts.push(shop);
    let retry_phase = p.shops[0].clone();
    let admitted = AdmittedPlan::freeze(p).unwrap();
    let m = materialize(&admitted, dir.path(), "reopen-commerce", &layout).unwrap();
    let mut base = spec(dir.path());
    base.address = "commerce_reopen".into();
    let request =
        planner_execution::request::ExecutorRequest::new(&base, m, Default::default()).unwrap();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, _) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(outcome.status, ExecutionStatus::Finished);
    assert_eq!(
        outcome
            .ledger
            .iter()
            .filter(|event| matches!(event, LedgerEvent::ShopCompleted { .. }))
            .count(),
        1
    );
    let trace = fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
    let steps: Vec<_> = trace
        .lines()
        .filter_map(|line| {
            if !line.starts_with("append:") {
                None
            } else if line.contains("\"stage\":\"1-7\"") {
                Some("fight")
            } else if line.contains("Planner@Rewards0@ToHome") {
                Some("claim")
            } else if line.contains("SS@Store@Begin") {
                Some("shop")
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        steps,
        ["fight", "claim", "shop", "fight", "claim", "shop", "fight"]
    );

    // A Fight-only retry still owns the reward check when the standalone reward was already handled.
    let mut retry = plan(&[("Fight", json!({"stage":"1-7"})), ("Award", json!({}))]);
    retry.shops.push(retry_phase);
    let prepared = materialize(
        &AdmittedPlan::freeze(retry).unwrap(),
        dir.path(),
        "retry-commerce",
        &layout,
    )
    .unwrap();
    base.address = "commerce_reopen_no_receipt".into();
    let request =
        planner_execution::request::ExecutorRequest::new(&base, prepared, Default::default())
            .unwrap();
    let (outcome, _) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(outcome.status, ExecutionStatus::RecoveryRequired);
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Unknown);
    assert_eq!(outcome.businesses[1].status, BusinessStatus::Succeeded);
    assert!(
        !outcome
            .ledger
            .iter()
            .any(|event| matches!(event, LedgerEvent::RewardObserved { .. }))
    );
}

#[test]
fn live_shop_gates_navigation_purchase_and_underfunded_completion() {
    let _lock = core_lock();
    for scenario in [
        "commerce_normal",
        "commerce_underfunded",
        "commerce_no_shop_ready",
        "commerce_expired",
        "commerce_gate_incomplete",
        "commerce_gate_ready",
        "commerce_plugin_failed",
        "commerce_empty_blacklist_normal",
        "commerce_empty_blacklist_underfunded",
        "commerce_stock",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let stock = scenario.ends_with("stock");
        let library = core_fixture(stock);
        let layout = layout(dir.path(), "Official", library);
        let mut shop = commerce_plan();
        if !scenario.starts_with("commerce_native") {
            shop.blacklist = vec!["家具零件".into()];
        }
        let p = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
        let m = materialize(&p, dir.path(), "shop", &layout).unwrap();
        let mut spec = m.apply_to(&spec_for_core(dir.path(), stock)).unwrap();
        spec.address = scenario.into();
        if scenario.ends_with("expired") {
            shop.available_until = 1;
        }
        if scenario.ends_with("incomplete") {
            shop.completed.clear();
        }
        let phase = planner_planning::shop::ShopPhase {
            plan: shop.clone(),
            after_task: 0,
            navigation: "Planner@Shop0".into(),
            purchase_params: json!({"task_names":["SS@Store@Begin"],"params":{"event_shop":{"blacklist":shop.blacklist}}}),
            blocked_reason: None,
            requires_live_eligibility: true,
            after_fight_reward: None,
        };
        let mut api = DynamicCore::load(library).unwrap();
        let cancel = Cancellation::new();
        let mut driver = planner_execution::driver::Driver::connect(
            &mut api,
            &spec,
            &m,
            &Session(true),
            &cancel,
        )
        .unwrap();
        let report = planner_execution::shop::execute_after_fight(
            &mut driver,
            &phase,
            &shop.completed,
            "task:0",
            !scenario.contains("_gate_"),
        )
        .unwrap();
        assert_eq!(
            report.business.status,
            if scenario.ends_with("normal") {
                BusinessStatus::Succeeded
            } else if scenario.ends_with("failed") || stock {
                BusinessStatus::Failed
            } else if scenario.ends_with("ready") {
                BusinessStatus::Unknown
            } else {
                BusinessStatus::Skipped
            }
        );
        let (_, reducer) = driver
            .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
            .unwrap();
        assert_eq!(
            reducer
                .finish("fixture", ExecutionStatus::Finished, None, vec![])
                .ledger
                .len(),
            usize::from(scenario.ends_with("normal"))
        );
        let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
        if stock {
            assert_eq!(
                report.business.reason,
                "core_patch_required:event_shop_result"
            );
            assert!(!trace.contains("append:"));
        }
        if scenario.contains("_gate_") {
            assert_eq!(report.navigation_outcome, "not_attempted");
            assert_eq!(
                report.business.reason,
                if scenario.ends_with("incomplete") {
                    "StagesIncomplete"
                } else {
                    "primary_task_not_verified"
                }
            );
            assert!(!trace.contains("append:"));
        }
        if scenario.ends_with("ready") || scenario.ends_with("expired") {
            assert!(!trace.contains("SS@Store@Begin"));
        }
    }
}
#[test]
fn live_reward_strips_marker_and_requires_receipt_with_learned_roi() {
    let _lock = core_lock();
    for scenario in ["commerce_normal", "commerce_no_receipt", "commerce_expired"] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let p = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
        let m = materialize(&p, dir.path(), "reward", &layout).unwrap();
        let mut spec = m.apply_to(&spec(dir.path())).unwrap();
        spec.address = scenario.into();
        let shop = commerce_plan();
        let marker = planner_planning::rewards::RewardMarker {
            activity_id: shop.activity_id.clone(),
            navigation: "Planner@Rewards0".into(),
            available_from: 0,
            available_until: if scenario.ends_with("expired") {
                1
            } else {
                i64::MAX
            },
            navigation_revision: "fixture".into(),
            page_source: planner_planning::shop::MissionPageSource {
                table: "activity_table.missionData".into(),
                catalog_commit: "a".repeat(40),
                activity_id: shop.activity_id.clone(),
                mission_ids: vec!["mission".into()],
            },
            claim_roi_key: "a".repeat(64),
        };
        let mut api = DynamicCore::load(fixture()).unwrap();
        let cancel = Cancellation::new();
        let mut driver = planner_execution::driver::Driver::connect(
            &mut api,
            &spec,
            &m,
            &Session(true),
            &cancel,
        )
        .unwrap();
        let result = planner_execution::reward::execute(
            &mut driver,
            Task {
                name: "Custom".into(),
                params: json!({"task_names":["Planner@Rewards0@ToHome"],"activity_reward":marker}),
            },
            &marker,
            "task:0",
        )
        .unwrap();
        assert_eq!(
            result.status,
            if scenario.ends_with("normal") {
                BusinessStatus::Succeeded
            } else if scenario.ends_with("expired") {
                BusinessStatus::Skipped
            } else {
                BusinessStatus::Unknown
            }
        );
        let (_, reducer) = driver
            .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
            .unwrap();
        let outcome = reducer.finish("fixture", ExecutionStatus::Finished, None, vec![]);
        if scenario.ends_with("normal") {
            assert!(matches!(
                &outcome.ledger[0],
                LedgerEvent::RewardObserved {
                    claim_roi: Some(_),
                    ..
                }
            ));
        } else {
            assert!(outcome.ledger.is_empty());
        }
        assert!(
            !fs::read_to_string(m.root.join("core-fixture-trace.txt"))
                .unwrap()
                .contains("activity_reward")
        );
    }
}

#[test]
fn live_no_proxy_rescue_requires_post_settlement_proxy_and_same_map() {
    let _lock = core_lock();
    for scenario in ["rescue_normal", "rescue_no_ready", "rescue_wrong_map"] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let p = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
        let m = materialize(&p, dir.path(), "rescue", &layout).unwrap();
        let mut spec = m.apply_to(&spec(dir.path())).unwrap();
        spec.address = scenario.into();
        let context = planner_planning::rescue::RescueContext {
            candidate: planner_planning::annihilation::RotationCandidate {
                stage_id: "camp_r_01".into(),
                name: "当前轮换".into(),
                available_from: 0,
                available_until: i64::MAX,
            },
            catalog_commit: "a".repeat(40),
            prepared_at: 0,
            owned_operators: Default::default(),
            operator_roster: None,
        };
        let source = planner_execution::request::RescueSource {
            annihilation_pages: vec![
                json!({"data":[{"id":1,"uploader_id":7661,"available":true,"content":"{\"stage_name\":\"camp_r_01\"}"}],"has_next":false}),
            ],
            scripts: BTreeMap::from([(
                1,
                json!({"stage_name":"camp_r_01","actions":[],"opers":[],"groups":[],"difficulty":1}),
            )]),
        };
        let mut api = DynamicCore::load(fixture()).unwrap();
        let cancel = Cancellation::new();
        let mut driver = planner_execution::driver::Driver::connect(
            &mut api,
            &spec,
            &m,
            &Session(true),
            &cancel,
        )
        .unwrap();
        let looked_up = std::cell::Cell::new(false);
        let lookup = |query, _, _: &planner_runtime::core::DynamicSession<'_>| {
            let planner_execution::worker::Query::Rescue {
                attempt_id,
                stage_id,
            } = query
            else {
                panic!("unexpected rescue query")
            };
            assert_eq!(attempt_id, spec.attempt_id);
            assert_eq!(stage_id, "camp_r_01");
            assert!(!looked_up.replace(true));
            Ok(planner_execution::worker::Reply::Rescue {
                script: Some(planner_planning::copilot::Script {
                    id: 1,
                    document: source.scripts[&1].clone(),
                }),
            })
        };
        driver.set_controller(&lookup);
        let trigger = driver
            .perform(
                Task {
                    name: "Fight".into(),
                    params: json!({"stage":"Annihilation","times":5}),
                },
                "task:0",
                planner_execution::evidence::TaskGoal::Annihilation {
                    stage: "Annihilation".into(),
                },
            )
            .unwrap();
        let report = planner_execution::rescue::execute(
            &mut driver,
            &context,
            "Annihilation",
            (scenario != "rescue_normal").then_some(&source),
            &trigger,
            "task:0",
        )
        .unwrap();
        assert_eq!(looked_up.get(), scenario == "rescue_normal");
        assert_eq!(report.verified, scenario.ends_with("normal"));
        assert_eq!(report.script_id, Some(1));
        driver
            .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
            .unwrap();
        m.verify_files().unwrap();
        let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
        assert_eq!(
            trace.lines().filter(|l| l.starts_with("connect:")).count(),
            1
        );
        assert_eq!(
            trace
                .lines()
                .filter(|l| l.starts_with("append:") && l.contains("annihilation-rescue.json"))
                .count(),
            1
        );
        assert!(
            m.root
                .join("rescue-navigation/phase-manifest.json")
                .is_file()
        );
        assert!(m.root.join("rescue-script/phase-manifest.json").is_file());
    }
}

#[test]
fn daily_engine_keeps_original_business_ids_and_isolates_missing_evidence() {
    let _lock = core_lock();
    for scenario in [
        "normal",
        "no_terminal",
        "commerce_normal",
        "commerce_underfunded",
        "commerce_plugin_failed",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut p = plan(&[
            ("Award", json!({"fixture_case":scenario})),
            ("Mall", json!({})),
        ]);
        if scenario.starts_with("commerce") {
            let mut shop = commerce_plan();
            shop.blacklist = vec!["家具零件".into()];
            p.shops.push(planner_planning::shop::ShopPhase{plan:shop.clone(),after_task:0,navigation:"Planner@Shop0".into(),purchase_params:json!({"task_names":["SS@Store@Begin"],"params":{"event_shop":{"blacklist":shop.blacklist}}}),blocked_reason:None,requires_live_eligibility:true,after_fight_reward:None});
            let mut repeated = p.shops[0].clone();
            repeated.after_task = 1;
            p.shops.push(repeated);
            p.shop_contexts.push(shop);
        }
        let m = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            "engine",
            &layout,
        )
        .unwrap();
        let mut base = spec(dir.path());
        base.address = scenario.into();
        let request =
            planner_execution::request::ExecutorRequest::new(&base, m, Default::default()).unwrap();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let (outcome, report) = planner_execution::engine::execute(
            &mut api,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(
            outcome
                .businesses
                .iter()
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>(),
            ["task:0", "task:1"]
        );
        assert_eq!(
            outcome.status,
            if scenario == "no_terminal" {
                ExecutionStatus::TimedOut
            } else if scenario == "commerce_plugin_failed" {
                ExecutionStatus::Failed
            } else {
                ExecutionStatus::Finished
            }
        );
        if scenario == "commerce_normal" {
            assert_eq!(
                outcome
                    .ledger
                    .iter()
                    .filter(|event| matches!(event, LedgerEvent::ShopCompleted { .. }))
                    .count(),
                1
            );
            assert_eq!(
                outcome
                    .ledger
                    .iter()
                    .filter(|event| matches!(event, LedgerEvent::ShopNavigation { .. }))
                    .count(),
                1
            );
            assert_eq!(outcome.businesses[0].task_ids.len(), 5);
            assert_eq!(report.task_ids.len(), 6);
        }
        if matches!(scenario, "commerce_underfunded" | "commerce_plugin_failed") {
            assert!(
                !outcome
                    .ledger
                    .iter()
                    .any(|event| matches!(event, LedgerEvent::ShopCompleted { .. }))
            );
            assert!(outcome.businesses.iter().all(|business| business.status
                == if scenario == "commerce_underfunded" {
                    BusinessStatus::Succeeded
                } else {
                    BusinessStatus::Failed
                }));
            assert!(outcome.interrupted_businesses.is_empty());
        }
        let trace =
            fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
        assert_eq!(
            trace.lines().filter(|l| l.starts_with("connect:")).count(),
            1
        );
    }
}

struct FakeDevice(std::process::Child);
impl Drop for FakeDevice {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn start_fixture_device(root: &Path) -> FakeDevice {
    fs::create_dir(root).unwrap();
    let source = root.join("sleep_device.c");
    fs::write(
        &source,
        r#"#include <windows.h>
#include <stdio.h>
#include <string.h>
int main(int argc,char **argv){
 if(argc>1 && strcmp(argv[1],"-s")==0){
  if(argc!=7 || strcmp(argv[3],"shell") || strcmp(argv[4],"am") ||
     strcmp(argv[5],"force-stop") || strcmp(argv[6],"com.hypergryph.arknights")) return 9;
  char path[MAX_PATH]; GetModuleFileNameA(NULL,path,MAX_PATH);
  strcat_s(path,MAX_PATH,".closedown");
  FILE *f=NULL; fopen_s(&f,path,"ab"); if(!f)return 8;
  fputs("closed\n",f); fclose(f); return 0;
 }
 Sleep(30000);return 0;
}
"#,
    )
    .unwrap();
    let executable = root.join("MuMuNxDevice.exe");
    let output = std::process::Command::new("cl.exe")
        .current_dir(root)
        .args(["/nologo", "/utf-8"])
        .arg(source)
        .arg(format!("/Fe:{}", executable.display()))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    FakeDevice(
        std::process::Command::new(executable)
            .args(["-v", "4242"])
            .spawn()
            .unwrap(),
    )
}
#[test]
fn independent_executor_obeys_ownership_admission_and_publishes_before_result() {
    let _lock = core_lock();
    for fail_closedown in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut device = start_fixture_device(&dir.path().join("fake-device"));
        let m = materialize(
            &AdmittedPlan::freeze(plan(&[("Award", json!({})), ("Mall", json!({}))])).unwrap(),
            dir.path(),
            "process",
            &layout,
        )
        .unwrap();
        let mut spec = spec(dir.path());
        let fake_device = dir.path().join("fake-device");
        spec.transport = planner_runtime::device::CoreTransport::mumu12(&fake_device, 4242);
        spec.adb = fake_device.join(if fail_closedown {
            "missing-adb.exe"
        } else {
            "MuMuNxDevice.exe"
        });
        let request =
            planner_execution::request::ExecutorRequest::new(&spec, m, Default::default()).unwrap();
        let mut worker = planner_runtime::worker::Worker::spawn_payload(
            Path::new(env!("CARGO_BIN_EXE_planner-executor")),
            &request.spec,
            &dir.path().join("control"),
            serde_json::to_value(&request).unwrap(),
        )
        .unwrap();
        let began = std::time::Instant::now();
        loop {
            let events = worker.poll().unwrap();
            if events
                .iter()
                .any(|e| matches!(e, planner_runtime::worker::Event::Ready))
            {
                break;
            }
            assert!(
                began.elapsed() < Duration::from_secs(10),
                "worker log: {:?}",
                fs::read_to_string(dir.path().join("control/worker.log"))
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !request
                .prepared
                .root
                .join("core-fixture-trace.txt")
                .exists()
        );
        worker.admit(true).unwrap();
        worker.wait(Duration::from_secs(20)).unwrap();
        let outcome = planner_execution::report::read_outcome(
            &request.prepared.root,
            &request.spec.attempt_id,
        )
        .unwrap();
        assert_eq!(
            outcome.status,
            if fail_closedown {
                ExecutionStatus::RecoveryRequired
            } else {
                ExecutionStatus::Finished
            }
        );
        if fail_closedown {
            assert_eq!(
                outcome.reason.as_deref(),
                Some("game_client_closedown_failed")
            );
        }
        assert!(
            outcome
                .businesses
                .iter()
                .all(|b| b.status == BusinessStatus::Succeeded)
        );
        assert_eq!(worker.report().unwrap().task_ids.len(), 2);
        assert!(device.0.try_wait().unwrap().is_none());
        let closed: serde_json::Value = serde_json::from_slice(
            &fs::read(request.prepared.root.join("client-closedown.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(closed["closed"], !fail_closedown);
        if !fail_closedown {
            assert_eq!(
                fs::read_to_string(request.spec.adb.with_extension("exe.closedown")).unwrap(),
                "closed\n"
            );
        }
        let trace =
            fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
        assert_eq!(
            trace.lines().filter(|l| l.starts_with("connect:")).count(),
            1
        );
    }
}

#[test]
fn independent_executor_cancel_and_parent_eof_stop_core_and_preserve_device() {
    let _lock = core_lock();
    for eof in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut device = start_fixture_device(&dir.path().join("fake-device"));
        let m = materialize(
            &AdmittedPlan::freeze(plan(&[("Award", json!({"fixture_case":"slow"}))])).unwrap(),
            dir.path(),
            "process",
            &layout,
        )
        .unwrap();
        let mut spec = spec(dir.path());
        let fake_device = dir.path().join("fake-device");
        spec.transport = planner_runtime::device::CoreTransport::mumu12(&fake_device, 4242);
        spec.adb = fake_device.join("MuMuNxDevice.exe");
        let request =
            planner_execution::request::ExecutorRequest::new(&spec, m, Default::default()).unwrap();
        let mut worker = planner_runtime::worker::Worker::spawn_payload(
            Path::new(env!("CARGO_BIN_EXE_planner-executor")),
            &request.spec,
            &dir.path().join("control"),
            serde_json::to_value(&request).unwrap(),
        )
        .unwrap();
        let began = std::time::Instant::now();
        let mut admitted = false;
        loop {
            for event in worker.poll().unwrap() {
                if matches!(event, planner_runtime::worker::Event::Ready) {
                    worker.admit(true).unwrap();
                    admitted = true;
                }
            }
            if admitted
                && fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt"))
                    .is_ok_and(|s| s.contains("append:"))
            {
                break;
            }
            assert!(
                began.elapsed() < Duration::from_secs(10),
                "worker log: {:?}",
                fs::read_to_string(dir.path().join("control/worker.log"))
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        if eof {
            worker.close_control();
        } else {
            worker.cancel().unwrap();
        }
        worker.wait(Duration::from_secs(20)).unwrap();
        let outcome = planner_execution::report::read_outcome(
            &request.prepared.root,
            &request.spec.attempt_id,
        )
        .unwrap();
        assert_eq!(outcome.status, ExecutionStatus::Cancelled);
        assert_eq!(outcome.businesses[0].status, BusinessStatus::Unknown);
        assert_eq!(outcome.businesses[0].task_ids, [1]);
        assert!(outcome.ledger.is_empty());
        assert!(device.0.try_wait().unwrap().is_none());
        let closed: serde_json::Value = serde_json::from_slice(
            &fs::read(request.prepared.root.join("client-closedown.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(closed["closed"], true);
        assert_eq!(
            fs::read_to_string(request.spec.adb.with_extension("exe.closedown")).unwrap(),
            "closed\n"
        );
        let trace =
            fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
        assert!(trace.contains("destroy:once"));
    }
}

#[test]
fn core_rejecting_a_frozen_base_plan_skips_processing_and_leaves_award_runnable() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    fs::create_dir_all(layout.base_resource.join("template/items")).unwrap();
    fs::write(
        layout.base_resource.join("template/items/out.png"),
        include_bytes!("fixtures/pixel.png"),
    )
    .unwrap();
    let mut p = plan(&[
        (
            "Infrast",
            json!({"mode":10000,"plan_index":0,"filename":"@file:rejected.json"}),
        ),
        ("Award", json!({})),
    ]);
    p.attachments.insert(
        "rejected.json".into(),
        Attachment::Json(json!({"plans":[{"rooms":{"manufacture":3}}]})),
    );
    let phase = serde_json::from_value(json!({
        "catalog_commit":"a".repeat(40),
        "recipes":[{"item_id":"out","name":"material","target":1,"tier":"T4","formula_id":"f","costs":{"in":1}}],
        "stock":{},"before_task":0,"navigation":"Planner@Processing0",
        "operators":[{"name":"工人","filename":"@file:operator.json","allowed_items":["out"]}]
    })).unwrap();
    p.attachments.insert(
        "operator.json".into(),
        Attachment::Json(json!({"plans":[{"rooms":{}}]})),
    );
    p.resource_tasks
        .extend(planner_planning::processing::processing_nodes(&phase).unwrap());
    p.processing.push(phase);
    for processing_failed in [false, true] {
        let mut p = p.clone();
        if processing_failed {
            let original = p.attachments.remove("rejected.json").unwrap();
            p.attachments.insert("accepted.json".into(), original);
            p.tasks[0]
                .params
                .insert("filename".into(), json!("@file:accepted.json"));
            p.core =
                serde_json::from_value(json!({"Infrast":{"filename":"rejected.json"}})).unwrap();
            p.processing.clear();
            p.processing_preparation_failed = true;
            p.businesses[0].state = daily::PreparedState::Failed {
                reason: "workshop data unavailable".into(),
            };
            p.failures.push(daily::BusinessFailure {
                id: "task:0".into(),
                kind: "preparation".into(),
                reason: "workshop data unavailable".into(),
            });
        }
        let prepared = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            if processing_failed {
                "rejected-plan-and-workshop"
            } else {
                "rejected-plan"
            },
            &layout,
        )
        .unwrap();
        let request = planner_execution::request::ExecutorRequest::new(
            &spec(dir.path()),
            prepared,
            Default::default(),
        )
        .unwrap();
        let mut core = DynamicCore::load(fixture()).unwrap();
        let (outcome, transport) = planner_execution::engine::execute(
            &mut core,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(outcome.status, ExecutionStatus::Finished);
        assert_eq!(outcome.businesses[0].status, BusinessStatus::Skipped);
        assert_eq!(outcome.businesses[0].details["infrast_plan_rejected"], true);
        assert_eq!(
            outcome.businesses[0]
                .details
                .get("preparation_failure")
                .is_some(),
            processing_failed
        );
        assert!(outcome.businesses[0].task_ids.is_empty());
        assert_eq!(outcome.businesses[1].status, BusinessStatus::Succeeded);
        assert_eq!(transport.task_ids.len(), 1);
        let trace =
            fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
        assert_eq!(
            trace
                .lines()
                .filter(|line| *line == "validate:Infrast")
                .count(),
            1
        );
        assert_eq!(
            trace
                .lines()
                .filter(|line| line.starts_with("append:"))
                .collect::<Vec<_>>(),
            ["append:{}"]
        );
    }
}

#[test]
fn full_daily_engine_executes_processing_phase_before_original_infrast() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    fs::create_dir_all(layout.base_resource.join("template/items")).unwrap();
    fs::write(
        layout.base_resource.join("template/items/out.png"),
        include_bytes!("fixtures/pixel.png"),
    )
    .unwrap();
    let mut p = plan(&[("Infrast", json!({})), ("Award", json!({}))]);
    p.attachments.insert(
        "operator.json".into(),
        Attachment::Json(json!({"plans":[]})),
    );
    let phase:planner_planning::processing::ProcessingPhase=serde_json::from_value(json!({"catalog_commit":"a".repeat(40),"recipes":[{"item_id":"out","name":"material","target":2,"tier":"T4","formula_id":"f","costs":{"in":1}}],"stock":{"out":0,"in":3},"before_task":0,"navigation":"Planner@Processing0","operators":[{"name":"工人","filename":"@file:operator.json","allowed_items":["out"]}]})).unwrap();
    p.resource_tasks
        .extend(planner_planning::processing::processing_nodes(&phase).unwrap());
    p.processing.push(phase);
    let m = materialize(
        &AdmittedPlan::freeze(p).unwrap(),
        dir.path(),
        "processing-engine",
        &layout,
    )
    .unwrap();
    let mut spec = spec(dir.path());
    spec.address = "processing_normal".into();
    let request =
        planner_execution::request::ExecutorRequest::new(&spec, m, Default::default()).unwrap();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, report) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(outcome.status, ExecutionStatus::Finished);
    assert_eq!(outcome.businesses.len(), 2);
    assert!(
        outcome
            .businesses
            .iter()
            .all(|b| b.status == BusinessStatus::Succeeded)
    );
    assert_eq!(
        outcome
            .ledger
            .iter()
            .filter_map(|e| match e {
                LedgerEvent::Processed {
                    business_id,
                    quantity,
                    ..
                } if business_id == "task:0" => Some(*quantity),
                _ => None,
            })
            .sum::<u64>(),
        2
    );
    assert!(outcome.businesses[0].task_ids.len() > 10);
    assert_eq!(
        outcome.businesses[0].task_ids.last(),
        Some(&(report.task_ids.len() as i32 - 1))
    );
}
#[test]
fn invalid_production_goal_is_rejected_before_any_core_load_or_connect() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut p = plan(&[("Infrast", json!({}))]);
    p.orundum = Some(planner_planning::daily::OrundumIntent {
        recipe: None,
        intent_id: "intent".into(),
        business_id: "task:0".into(),
        targets: vec![
            planner_planning::daily::ProductionTarget {
                facility: "Mfg".into(),
                index: 0,
                product: "OriginiumShard".into()
            };
            6
        ],
    });
    let m = materialize(
        &AdmittedPlan::freeze(p).unwrap(),
        dir.path(),
        "invalid-production",
        &layout,
    )
    .unwrap();
    let request =
        planner_execution::request::ExecutorRequest::new(&spec(dir.path()), m, Default::default())
            .unwrap();
    assert!(request.validate().is_err());
    assert!(
        !request
            .prepared
            .root
            .join("core-fixture-trace.txt")
            .exists()
    );
}

#[test]
fn independent_executor_waits_for_intent_ack_before_six_room_application() {
    let _lock = core_lock();
    for scenario in [
        "production",
        "production_incomplete",
        "production_denied",
        "production_late_offline",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut device = start_fixture_device(&dir.path().join("fake-device"));
        let mut p = plan(&[("Infrast", json!({}))]);
        p.orundum = Some(planner_planning::daily::OrundumIntent {
            recipe: None,
            intent_id: "intent".into(),
            business_id: "task:0".into(),
            targets: [
                ("Mfg", 0, "shard"),
                ("Mfg", 1, "gold"),
                ("Mfg", 2, "gold"),
                ("Mfg", 3, "record"),
                ("Trade", 0, "money"),
                ("Trade", 1, "orundum"),
            ]
            .into_iter()
            .map(
                |(facility, index, product)| planner_planning::daily::ProductionTarget {
                    facility: facility.into(),
                    index,
                    product: product.into(),
                },
            )
            .collect(),
        });
        let m = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            "process",
            &layout,
        )
        .unwrap();
        let mut spec = spec(dir.path());
        let fake_device = dir.path().join("fake-device");
        spec.transport = planner_runtime::device::CoreTransport::mumu12(&fake_device, 4242);
        spec.adb = fake_device.join("MuMuNxDevice.exe");
        spec.address = scenario.into();
        let request =
            planner_execution::request::ExecutorRequest::new(&spec, m, Default::default()).unwrap();
        let mut worker = planner_runtime::worker::Worker::spawn_payload(
            Path::new(env!("CARGO_BIN_EXE_planner-executor")),
            &request.spec,
            &dir.path().join("control"),
            serde_json::to_value(&request).unwrap(),
        )
        .unwrap();
        use planner_execution::worker::{Query, Reply, Response};
        use planner_runtime::worker::Event;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        'admission: loop {
            for event in worker.poll().unwrap() {
                match event {
                    Event::Ready => worker.admit(true).unwrap(),
                    Event::Query { request: payload } => {
                        let query: Query = serde_json::from_value(payload).unwrap();
                        let Query::Intent(intent) = &query else {
                            panic!("expected production intent query");
                        };
                        assert_eq!(intent.attempt_id, request.spec.attempt_id);
                        assert_eq!(intent.intent_id, "intent");
                        assert!(
                            !fs::read_to_string(
                                request.prepared.root.join("core-fixture-trace.txt")
                            )
                            .unwrap()
                            .contains("append:")
                        );
                        worker
                            .reply(
                                serde_json::to_value(Response {
                                    query,
                                    reply: Reply::Intent {
                                        allowed: !scenario.ends_with("denied"),
                                    },
                                })
                                .unwrap(),
                            )
                            .unwrap();
                        break 'admission;
                    }
                    _ => {}
                }
            }
            assert!(std::time::Instant::now() < deadline);
            worker.wait_for_activity(deadline.saturating_duration_since(std::time::Instant::now()));
        }
        worker.wait(Duration::from_secs(20)).unwrap();
        let outcome = planner_execution::report::read_outcome(
            &request.prepared.root,
            &request.spec.attempt_id,
        )
        .unwrap();
        assert_eq!(
            outcome.status,
            if scenario == "production" {
                ExecutionStatus::Finished
            } else if scenario.ends_with("late_offline") {
                ExecutionStatus::Disconnected
            } else {
                ExecutionStatus::RecoveryRequired
            }
        );
        assert_eq!(
            outcome
                .ledger
                .iter()
                .filter(|e| matches!(e, LedgerEvent::ProductionApplied { .. }))
                .count(),
            usize::from(scenario == "production" || scenario.ends_with("late_offline"))
        );
        if scenario.ends_with("denied") {
            assert!(
                !fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt"))
                    .unwrap()
                    .contains("append:")
            );
        }
        assert!(device.0.try_wait().unwrap().is_none());
        let closed: serde_json::Value = serde_json::from_slice(
            &fs::read(request.prepared.root.join("client-closedown.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(closed["closed"], true);
        assert_eq!(
            fs::read_to_string(request.spec.adb.with_extension("exe.closedown")).unwrap(),
            "closed\n"
        );
    }
}

#[test]
fn final_callback_after_task_exit_is_reduced_before_business_report() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = AdmittedPlan::freeze(plan(&[("Award", json!({"fixture_case":"late_error"}))])).unwrap();
    let m = materialize(&p, dir.path(), "late", &layout).unwrap();
    let request =
        planner_execution::request::ExecutorRequest::new(&spec(dir.path()), m, Default::default())
            .unwrap();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, report) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(outcome.status, ExecutionStatus::Failed);
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Failed);
    assert_eq!(report.callback_count, 4);
}

#[test]
fn final_disconnect_dominates_earlier_success_and_failure_without_replay() {
    let _lock = core_lock();
    for initial in ["late_offline", "failed_late_offline"] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let p = AdmittedPlan::freeze(plan(&[("Award", json!({"fixture_case":initial}))])).unwrap();
        let m = materialize(&p, dir.path(), "late-offline", &layout).unwrap();
        let request = planner_execution::request::ExecutorRequest::new(
            &spec(dir.path()),
            m,
            Default::default(),
        )
        .unwrap();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let (outcome, _) = planner_execution::engine::execute(
            &mut api,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(outcome.status, ExecutionStatus::Disconnected);
        assert_eq!(outcome.businesses[0].status, BusinessStatus::Unknown);
        assert_eq!(outcome.interrupted_businesses, ["task:0"]);
    }
}

#[test]
fn adb_reconnect_is_allowed_and_terminal_disconnect_stops_remaining_tasks() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = AdmittedPlan::freeze(plan(&[
        ("Recruit", json!({"fixture_case":"adb_reconnected"})),
        ("Mall", json!({"fixture_case":"adb_disconnect"})),
        ("Award", json!({})),
    ]))
    .unwrap();
    let m = materialize(&p, dir.path(), "adb-disconnect", &layout).unwrap();
    let request =
        planner_execution::request::ExecutorRequest::new(&spec(dir.path()), m, Default::default())
            .unwrap();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, report) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(outcome.status, ExecutionStatus::Disconnected);
    assert_eq!(report.task_ids, [1, 2]);
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Succeeded);
    assert_eq!(outcome.businesses[1].status, BusinessStatus::Unknown);
    assert_eq!(outcome.businesses[2].status, BusinessStatus::Queued);
}

#[test]
fn stopped_core_waits_for_its_terminal_callback_before_next_static_or_dynamic_append() {
    let _lock = core_lock();
    for dynamic in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let p = AdmittedPlan::freeze(plan(&[
            ("Custom", json!({"fixture_case":"delayed"})),
            ("Custom", json!({"fixture_case":"delayed"})),
        ]))
        .unwrap();
        let m = materialize(&p, dir.path(), "delayed", &layout).unwrap();
        let spec = m.apply_to(&spec(dir.path())).unwrap();
        let cancel = Cancellation::new();
        let mut api = DynamicCore::load(fixture()).unwrap();
        if dynamic {
            let mut driver = planner_execution::driver::Driver::connect(
                &mut api,
                &spec,
                &m,
                &Session(true),
                &cancel,
            )
            .unwrap();
            let observation = driver
                .perform(
                    spec.tasks[0].clone(),
                    "task:0",
                    planner_execution::evidence::TaskGoal::Nodes {
                        all: vec!["LateBusiness".into()],
                        any: vec![],
                    },
                )
                .unwrap();
            assert!(observation.nodes.iter().any(|n| n.node == "LateBusiness"));
            assert_eq!(
                driver.reducer.result_for_task(1).unwrap().status,
                BusinessStatus::Succeeded
            );
            driver
                .perform(
                    spec.tasks[1].clone(),
                    "task:1",
                    planner_execution::evidence::TaskGoal::Nodes {
                        all: vec!["LateBusiness".into()],
                        any: vec![],
                    },
                )
                .unwrap();
            assert_eq!(
                driver.reducer.result_for_task(2).unwrap().status,
                BusinessStatus::Succeeded
            );
            driver
                .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
                .unwrap();
        } else {
            let outcome = execute_static(&mut api, &m, &spec, &Session(true), &cancel).unwrap();
            assert_eq!(outcome.status, ExecutionStatus::Finished);
            assert!(
                outcome
                    .businesses
                    .iter()
                    .all(|r| r.status == BusinessStatus::Succeeded)
            );
        }
        let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
        assert!(!trace.contains("append_before_terminal"));
        assert_eq!(
            trace.lines().filter(|l| l.starts_with("connect:")).count(),
            1
        );
        assert_eq!(
            trace.lines().filter(|l| l.starts_with("append:")).count(),
            2
        );
    }
}
#[test]
fn foreign_terminal_callbacks_cannot_release_fence_and_deadline_keeps_id() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = AdmittedPlan::freeze(plan(&[
        ("Award", json!({"fixture_case":"delayed_missing_terminal"})),
        ("Mall", json!({})),
    ]))
    .unwrap();
    let m = materialize(&p, dir.path(), "missing-terminal", &layout).unwrap();
    let mut spec = spec(dir.path());
    spec.execution_timeout_seconds = 1;
    let request =
        planner_execution::request::ExecutorRequest::new(&spec, m, Default::default()).unwrap();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, report) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(outcome.status, ExecutionStatus::TimedOut);
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Unknown);
    assert_eq!(report.task_ids, [1]);
    assert_eq!(outcome.businesses[1].status, BusinessStatus::Queued);
}

#[test]
fn startup_offline_dialog_and_unrelated_fields_do_not_trigger_disconnect() {
    let _lock = core_lock();
    for (kind, case) in [
        ("StartUp", "startup_dialog"),
        ("Award", "unrelated_offline_field"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut source_plan = plan(&[("Award", json!({"fixture_case":case})), ("Mall", json!({}))]);
        source_plan.tasks[0].task_type = kind.into();
        let p = AdmittedPlan::freeze(source_plan).unwrap();
        let m = materialize(&p, dir.path(), "dialog", &layout).unwrap();
        let request = planner_execution::request::ExecutorRequest::new(
            &spec(dir.path()),
            m,
            Default::default(),
        )
        .unwrap();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let (outcome, report) = planner_execution::engine::execute(
            &mut api,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(outcome.status, ExecutionStatus::Finished);
        assert!(
            outcome
                .businesses
                .iter()
                .all(|r| r.status == BusinessStatus::Succeeded)
        );
        assert_eq!(report.task_ids, [1, 2]);
    }
}

#[test]
fn fixture_trace_preserves_append_while_cancellation_watcher_reads() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap();
    let m = materialize(&p, dir.path(), "trace-sharing", &layout).unwrap();
    let spec = m.apply_to(&spec(dir.path())).unwrap();
    let cancel = Cancellation::new();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let mut session =
        planner_runtime::core::DynamicSession::connect(&mut api, &spec, &Session(true), &cancel)
            .unwrap();
    let path = m.root.join("core-fixture-trace.txt");
    // Hold the watcher's read handle across append to reproduce the sharing race.
    let reader = fs::File::open(&path).unwrap();
    assert_eq!(session.run_task(&spec.tasks[0]).unwrap(), 1);
    let trace = fs::read_to_string(&path).unwrap();
    assert!(
        trace.lines().any(|line| line.starts_with("append:")),
        "{trace}"
    );
    drop(reader);
    session
        .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
        .unwrap();
}

#[test]
fn cancellation_during_terminal_fence_stops_without_appending_next_stage() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = AdmittedPlan::freeze(plan(&[
        ("Award", json!({"fixture_case":"delayed_missing_terminal"})),
        ("Mall", json!({})),
    ]))
    .unwrap();
    let m = materialize(&p, dir.path(), "cancel-fence", &layout).unwrap();
    let request =
        planner_execution::request::ExecutorRequest::new(&spec(dir.path()), m, Default::default())
            .unwrap();
    let cancel = std::sync::Arc::new(Cancellation::new());
    let thread_cancel = cancel.clone();
    let path = request.prepared.root.join("core-fixture-trace.txt");
    let signal = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        loop {
            if fs::read_to_string(&path).is_ok_and(|text| text.contains("append:")) {
                std::thread::sleep(Duration::from_millis(30));
                thread_cancel.cancel();
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, report) =
        planner_execution::engine::execute(&mut api, &request, &Session(true), &cancel).unwrap();
    signal.join().unwrap();
    assert_eq!(outcome.status, ExecutionStatus::Cancelled);
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Unknown);
    assert_eq!(report.task_ids, [1]);
    assert!(outcome.interrupted_businesses.contains(&"task:0".into()));
}

#[test]
fn cooperative_yield_finishes_the_active_chain_and_leaves_the_next_business_pending() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = AdmittedPlan::freeze(plan(&[
        ("Award", json!({"fixture_case":"delayed"})),
        ("Mall", json!({})),
    ]))
    .unwrap();
    let m = materialize(&p, dir.path(), "yield-fence", &layout).unwrap();
    let request =
        planner_execution::request::ExecutorRequest::new(&spec(dir.path()), m, Default::default())
            .unwrap();
    let cancel = std::sync::Arc::new(Cancellation::new());
    let thread_cancel = cancel.clone();
    let path = request.prepared.root.join("core-fixture-trace.txt");
    let signal = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        loop {
            if fs::read_to_string(&path).is_ok_and(|text| text.contains("append:")) {
                std::thread::sleep(Duration::from_millis(30));
                thread_cancel.request_yield();
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, report) =
        planner_execution::engine::execute(&mut api, &request, &Session(true), &cancel).unwrap();
    signal.join().unwrap();
    assert_eq!(outcome.status, ExecutionStatus::Yielded);
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Succeeded);
    assert_eq!(outcome.businesses[1].status, BusinessStatus::Queued);
    assert_eq!(report.task_ids, [1]);
    assert!(outcome.interrupted_businesses.is_empty());
}

#[test]
fn processing_preparation_failure_preserves_shift_disconnect_unknown_and_evidence() {
    let _lock = core_lock();
    for case in ["normal", "disconnect"] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut p = plan(&[("Infrast", json!({"fixture_case":case}))]);
        p.failures.push(planner_planning::daily::BusinessFailure {
            id: "task:0".into(),
            kind: "processing".into(),
            reason: "frozen processing catalog unavailable".into(),
        });
        let m = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            "partial-processing",
            &layout,
        )
        .unwrap();
        let request = planner_execution::request::ExecutorRequest::new(
            &spec(dir.path()),
            m,
            Default::default(),
        )
        .unwrap();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let (outcome, _) = planner_execution::engine::execute(
            &mut api,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(outcome.businesses[0].task_ids, [1]);
        assert!(!outcome.businesses[0].evidence.is_empty());
        assert_eq!(
            outcome.businesses[0].status,
            if case == "disconnect" {
                BusinessStatus::Unknown
            } else {
                BusinessStatus::Failed
            }
        );
        assert_eq!(
            outcome.status,
            if case == "disconnect" {
                ExecutionStatus::Disconnected
            } else {
                ExecutionStatus::Failed
            }
        );
        assert!(
            outcome.businesses[0]
                .details
                .get("preparation_failure")
                .is_some()
        );
    }
}

#[test]
fn confirmed_no_proxy_without_optional_public_backup_is_known_failure() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut p = plan(&[("Fight", json!({"stage":"Annihilation"}))]);
    p.annihilation_rescue = Some(planner_planning::rescue::RescueContext {
        candidate: planner_planning::annihilation::RotationCandidate {
            stage_id: "camp_r_01".into(),
            name: "当前轮换".into(),
            available_from: 0,
            available_until: i64::MAX,
        },
        catalog_commit: "a".repeat(40),
        prepared_at: 0,
        owned_operators: Default::default(),
        operator_roster: None,
    });
    let m = materialize(
        &AdmittedPlan::freeze(p).unwrap(),
        dir.path(),
        "missing-backup",
        &layout,
    )
    .unwrap();
    let mut spec = spec(dir.path());
    spec.address = "rescue_normal".into();
    let request =
        planner_execution::request::ExecutorRequest::new(&spec, m, Default::default()).unwrap();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, _) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(outcome.status, ExecutionStatus::Failed, "{outcome:#?}");
    assert_eq!(outcome.businesses[0].status, BusinessStatus::Failed);
    assert!(!outcome.businesses[0].evidence.is_empty());
    assert!(
        outcome.businesses[0].details["dynamic"]["rescue_unavailable"]
            .as_bool()
            .unwrap()
    );
}

#[test]
fn native_startup_login_requires_ordered_game_start_and_home_receipt() {
    let _lock = core_lock();
    for receipt in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut p = plan(&[(
            "Award",
            json!({"fixture_case":if receipt{"login_receipt"}else{"chain_only"}}),
        )]);
        p.tasks[0].task_type = "StartUp".into();
        let m = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            "login",
            &layout,
        )
        .unwrap();
        let request = planner_execution::request::ExecutorRequest::new(
            &spec(dir.path()),
            m,
            Default::default(),
        )
        .unwrap();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let (outcome, _) = planner_execution::engine::execute(
            &mut api,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(
            outcome.status,
            if receipt {
                ExecutionStatus::Finished
            } else {
                ExecutionStatus::RecoveryRequired
            }
        );
        let logins: Vec<_> = outcome
            .ledger
            .iter()
            .filter(|event| matches!(event, LedgerEvent::LoginSucceeded { .. }))
            .collect();
        assert_eq!(logins.len(), usize::from(receipt));
        if let Some(LedgerEvent::LoginSucceeded {
            business_id,
            started_at_ms,
            observed_at_ms,
            evidence,
        }) = logins.first()
        {
            assert_eq!(business_id, "task:0");
            assert!(observed_at_ms >= started_at_ms);
            assert_eq!(evidence.len(), 2);
        }
    }
}

#[test]
fn shop_preparation_failure_after_verified_fight_is_failed_and_preserves_independent_facts() {
    let _lock = core_lock();
    for disconnected in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut p = plan(&[
            ("Award", json!({})),
            ("Fight", json!({"stage":"1-7"})),
            ("Award", json!({})),
            ("Infrast", json!({})),
        ]);
        p.tasks[0].task_type = "StartUp".into();
        let shop = commerce_plan();
        let (phase, nodes) = planner_planning::shop::phase(&shop, 1, 0).unwrap().unwrap();
        assert!(nodes.is_empty());
        assert_eq!(phase.blocked_reason.as_deref(), Some("entry_missing"));
        p.shops.push(phase);
        let m = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            "shop-preparation",
            &layout,
        )
        .unwrap();
        let mut spec = spec(dir.path());
        spec.address = if disconnected {
            "shop_preparation_disconnect"
        } else {
            "shop_preparation"
        }
        .into();
        let request =
            planner_execution::request::ExecutorRequest::new(&spec, m, Default::default()).unwrap();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let (outcome, report) = planner_execution::engine::execute(
            &mut api,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(
            outcome.status,
            if disconnected {
                ExecutionStatus::Disconnected
            } else {
                ExecutionStatus::Failed
            }
        );
        let fight = outcome
            .businesses
            .iter()
            .find(|business| business.id == "task:1")
            .unwrap();
        assert_eq!(
            fight.status,
            if disconnected {
                BusinessStatus::Unknown
            } else {
                BusinessStatus::Failed
            }
        );
        assert!(!fight.task_ids.is_empty());
        assert!(!fight.evidence.is_empty());
        assert!(outcome.ledger.iter().any(|event|matches!(event,LedgerEvent::LoginSucceeded{business_id,..} if business_id=="task:0")));
        assert!(!outcome.ledger.iter().any(|event| matches!(
            event,
            LedgerEvent::ShopCompleted { .. } | LedgerEvent::ShopNavigation { .. }
        )));
        if !disconnected {
            assert_eq!(report.task_ids.len(), 4);
            assert_eq!(fight.reason, "entry_missing");
            assert_eq!(fight.details["observed_settlements"], 1);
            for id in ["task:2", "task:3"] {
                assert_eq!(
                    outcome
                        .businesses
                        .iter()
                        .find(|business| business.id == id)
                        .unwrap()
                        .status,
                    BusinessStatus::Succeeded
                );
            }
        }
        let trace =
            fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
        assert!(!trace.contains("Planner@Shop"));
        assert!(!trace.contains("SS@Store@Begin"));
    }
}

#[test]
fn ordinary_activity_commerce_runs_after_unknown_fight_with_reward_before_purchase() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let mut shop = commerce_plan();
    shop.shop_completed = true;
    shop.garbage = false;
    let mut p = plan(&[("Fight", json!({"stage":"1-7"})), ("Award", json!({}))]);
    let marker = planner_planning::rewards::RewardMarker {
        activity_id: shop.activity_id.clone(),
        navigation: "Planner@Rewards0".into(),
        available_from: 0,
        available_until: i64::MAX,
        navigation_revision: "fixture".into(),
        page_source: planner_planning::shop::MissionPageSource {
            table: "activity_table.missionData".into(),
            catalog_commit: "a".repeat(40),
            activity_id: shop.activity_id.clone(),
            mission_ids: vec!["mission".into()],
        },
        claim_roi_key: "a".repeat(64),
    };
    p.shops.push(planner_planning::shop::ShopPhase {
        plan:shop.clone(),after_task:0,navigation:"Planner@Shop0".into(),
        purchase_params:json!({"task_names":["SS@Store@Begin"],"params":{"event_shop":{"blacklist":["模组增补仪","模组增补条","家具零件"]}}}),
        blocked_reason:None,requires_live_eligibility:true,
        after_fight_reward:Some(planner_planning::rewards::RewardTask {
            name:"activity reward".into(),task_type:"Custom".into(),
            params:json!({"task_names":["Planner@Rewards0@ToHome"],"activity_reward":marker}),marker,
        }),
    });
    p.shop_contexts.push(shop);
    let m = materialize(
        &AdmittedPlan::freeze(p).unwrap(),
        dir.path(),
        "ordinary-commerce",
        &layout,
    )
    .unwrap();
    let mut base = spec(dir.path());
    base.address = "commerce_blacklist".into();
    let request =
        planner_execution::request::ExecutorRequest::new(&base, m, Default::default()).unwrap();
    let mut api = DynamicCore::load(fixture()).unwrap();
    let (outcome, _) = planner_execution::engine::execute(
        &mut api,
        &request,
        &Session(true),
        &Cancellation::new(),
    )
    .unwrap();
    let fight = outcome
        .businesses
        .iter()
        .find(|b| b.id == "task:0")
        .unwrap();
    assert_eq!(fight.status, BusinessStatus::Unknown); // no settlement was fabricated
    assert_eq!(
        fight.details["shop:event"]["navigation_outcome"],
        "succeeded"
    );
    assert!(
        outcome
            .ledger
            .iter()
            .any(|l| matches!(l, LedgerEvent::ShopCompleted { .. }))
    );
    assert!(
        outcome
            .ledger
            .iter()
            .any(|l| matches!(l, LedgerEvent::RewardObserved { .. }))
    );
    let trace = fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
    assert!(trace.find("Planner@Rewards0@ToHome").unwrap() < trace.find("SS@Store@Begin").unwrap());
    assert!(trace.contains("家具零件"));
}

#[test]
fn activity_shop_checks_rewards_and_store_between_single_medicine_runs() {
    let _lock = core_lock();
    for (scenario, expected_doses) in [
        ("commerce_medicine", 2),
        ("commerce_medicine_wrong_stage", 1),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut shop = commerce_plan();
        shop.all_stages_window = Some(0..i64::MAX);
        shop.mission_page_source.mission_ids.push("mission".into());
        let marker = planner_planning::rewards::RewardMarker {
            activity_id: shop.activity_id.clone(),
            navigation: "Planner@Rewards0".into(),
            available_from: shop.available_from,
            available_until: shop.available_until,
            navigation_revision: shop.navigation_revision.clone(),
            page_source: shop.mission_page_source.clone(),
            claim_roi_key: planner_planning::rewards::reward_roi_key(&shop),
        };
        let mut p = plan(&[("Fight", json!({"stage":"1-7"}))]);
        p.core = serde_json::from_value(json!({"Fight":{"medicine":12,"medicine_expire_days":2}}))
            .unwrap();
        p.shop_medicine
            .insert("task:0".into(), shop.activity_id.clone());
        p.resource_tasks.insert(
            "Planner@Shop0@FromActivity".into(),
            json!({"algorithm":"JustReturn"}),
        );
        p.shops.push(planner_planning::shop::ShopPhase {
            plan: shop.clone(), after_task: 0, navigation: "Planner@Shop0".into(),
            purchase_params: json!({"task_names":["SS@Store@Begin"],"params":{"event_shop":{"blacklist":["家具零件"]}}}),
            blocked_reason: None, requires_live_eligibility: true,
            after_fight_reward: Some(planner_planning::rewards::RewardTask {
                name:"activity reward".into(),task_type:"Custom".into(),
                params:json!({"task_names":["Planner@Rewards0@ToHome"],"activity_reward":marker}),marker,
            }),
        });
        p.shop_contexts.push(shop);
        let admitted = AdmittedPlan::freeze(p).unwrap();
        let prepared = materialize(&admitted, dir.path(), "single-medicine", &layout).unwrap();
        let mut base = spec(dir.path());
        base.address = scenario.into();
        let request =
            planner_execution::request::ExecutorRequest::new(&base, prepared, Default::default())
                .unwrap();
        let mut api = DynamicCore::load(fixture()).unwrap();
        let (outcome, _) = planner_execution::engine::execute(
            &mut api,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(outcome.status, ExecutionStatus::Finished);
        assert_eq!(
            outcome
                .ledger
                .iter()
                .any(|l| matches!(l, LedgerEvent::ShopCompleted { .. })),
            expected_doses == 2
        );
        let trace =
            fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
        let steps: Vec<_> = trace
            .lines()
            .filter_map(|line| {
                let params: Value = serde_json::from_str(line.strip_prefix("append:")?).ok()?;
                if params.get("stage").is_some() {
                    assert_eq!(params["medicine_expire_days"], 0);
                    assert_eq!(params["stone"], 0);
                    return Some(if params["medicine"] == 1 {
                        "dose"
                    } else {
                        assert_eq!(params["medicine"], 0);
                        "natural"
                    });
                }
                match params["task_names"][0].as_str() {
                    Some("Planner@Rewards0@ToHome") => Some("reward"),
                    Some("SS@Store@Begin") => Some("shop"),
                    _ => None,
                }
            })
            .collect();
        let mut expected = vec!["natural", "reward", "shop"];
        for _ in 0..expected_doses {
            expected.extend(["dose", "reward", "shop"]);
        }
        assert_eq!(steps, expected);
        assert!(!trace.contains("Planner@Shop0@ToHome"));
    }
}

#[test]
fn direct_nested_event_shop_cannot_bypass_live_shop_permission() {
    let dir = tempfile::tempdir().unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let p = plan(&[(
        "Custom",
        json!({"task_names":["SS@Store@Begin"],"params":{"event_shop":{"blacklist":["家具零件"]}}}),
    )]);
    let m = materialize(
        &AdmittedPlan::freeze(p).unwrap(),
        dir.path(),
        "direct-shop",
        &layout,
    )
    .unwrap();
    let request =
        planner_execution::request::ExecutorRequest::new(&spec(dir.path()), m, Default::default())
            .unwrap();
    assert!(
        request
            .validate()
            .unwrap_err()
            .to_string()
            .contains("guarded ShopPhase")
    );
    assert!(
        !request
            .prepared
            .root
            .join("core-fixture-trace.txt")
            .exists()
    );
}

#[test]
fn selected_raid_badge_skips_completed_battles_and_requires_explicit_gray_before_copilot() {
    use planner_planning::{
        clearance::{ClearancePlan, ClearanceTarget, MissingCopilot, TargetKind},
        copilot::CopilotTarget,
    };
    let _lock = core_lock();
    for (scenario, missing_copilot) in [
        ("clearance_badge_white", false),
        ("clearance_badge_leaf_white", false),
        ("clearance_badge_leaf_gray", false),
        ("clearance_badge_gray", false),
        ("clearance_badge_unknown", false),
        ("clearance_badge_bad_header", false),
        ("clearance_badge_ambiguous", false),
        ("clearance_badge_gray", true),
        ("clearance_badge_white", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let layout = layout(dir.path(), "Official", fixture());
        let mut p = plan(&[("Fight", json!({"stage":"1-7"}))]);
        p.tasks[0].task_type = "Clearance".into();
        p.tasks[0].params.clear();
        p.attachments.insert(
            "script.json".into(),
            Attachment::Json(json!({"stage_name":"stage_x","actions":[]})),
        );
        let target = ClearanceTarget {
            target: CopilotTarget {
                script_id: 1,
                stage_id: "stage_x".into(),
                code: "EX-1".into(),
                is_raid: true,
                game_stage_id: "stage_x#f#".into(),
            },
            filename: if missing_copilot || scenario.ends_with("white") {
                None
            } else {
                Some("@file:script.json".into())
            },
            script_stage_id: "stage_x".into(),
            navigation: "Planner@Clearance0".into(),
            zone_id: "zone".into(),
            kind: if missing_copilot || scenario.ends_with("white") {
                TargetKind::RaidProbe
            } else {
                TargetKind::Battle
            },
            prerequisites: vec![],
            formation_group: None,
        };
        p.clearance = Some(ClearancePlan {
            activity_id: "activity".into(),
            activity_name: "活动".into(),
            targets: vec![target],
            completed: Default::default(),
            required: vec![("stage_x".into(), true)],
            catalog_complete: true,
            catalog_commit: "a".repeat(40),
            available_from: 0,
            available_until: i64::MAX,
            selection: vec![],
            missing_copilots: if missing_copilot {
                vec![MissingCopilot {
                    stage: ("stage_x".into(), true),
                    code: "EX-1".into(),
                    region: "EX".into(),
                }]
            } else {
                vec![]
            },
            before_task: Some(0),
            reopen_operators: None,
            reopen_proxy_medicine: None,
            operator_roster: None,
        });
        let m = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            "badge",
            &layout,
        )
        .unwrap();
        let image = if scenario.ends_with("white") || scenario.ends_with("bad_header") {
            raid_image(include_bytes!(
                "../assets/custom-maa-planner/raid-completed.png"
            ))
        } else if scenario.ends_with("gray") {
            raid_image(include_bytes!(
                "../assets/custom-maa-planner/raid-incomplete.png"
            ))
        } else {
            png::encode(&image::DynamicImage::new_rgb8(1280, 720)).unwrap()
        };
        fs::write(m.root.join("raid-image.png"), image).unwrap();
        let mut spec = m.apply_to(&spec(dir.path())).unwrap();
        spec.address = scenario.into();
        let request = planner_execution::request::ExecutorRequest {
            spec,
            prepared: m.clone(),
            dynamic: Default::default(),
        };
        let mut api = DynamicCore::load(fixture()).unwrap();
        let cancel = Cancellation::new();
        let (outcome, _) =
            planner_execution::engine::execute(&mut api, &request, &Session(true), &cancel)
                .unwrap();
        let clears: Vec<_> = outcome
            .ledger
            .iter()
            .filter(|e| matches!(e, LedgerEvent::StageCleared { is_raid: true, .. }))
            .collect();
        let phase = fs::read_dir(&m.root)
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| {
                e.file_name().to_string_lossy().starts_with("raid-")
                    && e.path().join("resource").is_dir()
            })
            .unwrap()
            .path();
        for (name, expected) in [
            (
                "custom-maa-planner/custom-maa-planner-raid-completed.png",
                include_bytes!("../assets/custom-maa-planner/raid-completed.png").as_slice(),
            ),
            (
                "custom-maa-planner/custom-maa-planner-raid-incomplete.png",
                include_bytes!("../assets/custom-maa-planner/raid-incomplete.png").as_slice(),
            ),
        ] {
            assert_eq!(
                fs::read(phase.join("resource/template").join(name)).unwrap(),
                expected
            );
        }
        let known = scenario.ends_with("white") || scenario.ends_with("gray");
        assert_eq!(
            clears.len(),
            usize::from(known && (!missing_copilot || scenario.ends_with("white"))),
            "{scenario}"
        );
        if scenario.ends_with("white") {
            assert!(
                matches!(clears[0],LedgerEvent::StageCleared{script_id:0,evidence,..} if evidence.len()>=2)
            );
        }
        let trace = fs::read_to_string(m.root.join("core-fixture-trace.txt")).unwrap();
        assert_eq!(
            trace.contains("\"copilot_list\""),
            scenario.ends_with("gray") && !missing_copilot,
            "{scenario}: {trace}"
        );
        if !known {
            assert!(
                outcome
                    .businesses
                    .iter()
                    .any(|b| b.reason == "raid_completion_unverified")
            );
        }
        if missing_copilot {
            assert!(!trace.contains("\"stage\":\"1-7\""), "{trace}");
            let missing =
                &outcome.businesses[0].details["dynamic"]["clearance"]["missing_raid_copilot"];
            assert_eq!(
                missing.as_str(),
                scenario.ends_with("gray").then_some("EX-1")
            );
        }
    }
}

#[test]
fn explicit_recipe_is_native_and_stock_rejects_it_without_running_infrast() {
    let _lock = core_lock();
    for (scenario, recipe, native_recipe, expected_reason) in [
        (
            "native_recipe_device",
            "device",
            "Device",
            "explicit_shard_recipe_verified",
        ),
        (
            "native_recipe_rock",
            "orirock",
            "Orirock",
            "explicit_shard_recipe_verified",
        ),
        (
            "native_recipe_missing",
            "device",
            "Device",
            "explicit_shard_recipe_not_verified",
        ),
        (
            "native_recipe_rock_wrong",
            "device",
            "Device",
            "explicit_shard_recipe_not_verified",
        ),
        (
            "native_recipe_failed",
            "device",
            "Device",
            "explicit_shard_recipe_not_verified",
        ),
        (
            "stock_daily",
            "device",
            "Device",
            "core_patch_required:originium_shard_recipe",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let stock = scenario == "stock_daily";
        let library = core_fixture(stock);
        let layout = layout(dir.path(), "Official", library);
        let p = plan(&[
            (
                "Infrast",
                json!({"planner_shard_recipe":recipe,"replenish":true}),
            ),
            ("Infrast", json!({})),
        ]);
        let m = materialize(
            &AdmittedPlan::freeze(p).unwrap(),
            dir.path(),
            "recipe",
            &layout,
        )
        .unwrap();
        let root = m.root.clone();
        let mut spec = spec_for_core(dir.path(), stock);
        spec.address = scenario.into();
        let request =
            planner_execution::request::ExecutorRequest::new(&spec, m, Default::default()).unwrap();
        let mut api = DynamicCore::load(library).unwrap();
        let (outcome, _) = planner_execution::engine::execute(
            &mut api,
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        let result = &outcome.businesses[0];
        assert_eq!(result.reason, expected_reason);
        assert_eq!(
            result.status,
            if expected_reason == "explicit_shard_recipe_verified" {
                BusinessStatus::Succeeded
            } else {
                BusinessStatus::Failed
            }
        );
        assert_eq!(outcome.businesses[1].status, BusinessStatus::Succeeded);
        let trace = fs::read_to_string(root.join("core-fixture-trace.txt")).unwrap();
        let params: Vec<Value> = trace
            .lines()
            .filter_map(|line| line.strip_prefix("append:"))
            .map(|params| serde_json::from_str(params).unwrap())
            .collect();
        if stock {
            assert!(result.task_ids.is_empty());
            assert_eq!(params, [json!({})]);
        } else {
            assert_eq!(params.len(), 2);
            assert_eq!(
                params[0],
                json!({"originium_shard_recipe":native_recipe,"replenish":true})
            );
            assert_eq!(params[1], json!({}));
        }
    }
}

#[test]
fn stock_daily_tasks_complete_with_native_callbacks() {
    let _lock = core_lock();
    let directory = tempfile::tempdir().unwrap();
    let library = core_fixture(true);
    let layout = layout(directory.path(), "Official", library);
    let prepared = materialize(
        &AdmittedPlan::freeze(plan(&[("Award", json!({}))])).unwrap(),
        directory.path(),
        "stock-daily",
        &layout,
    )
    .unwrap();
    let mut spec = prepared
        .apply_to(&spec_for_core(directory.path(), true))
        .unwrap();
    spec.address = "stock_daily".into();
    let mut api = DynamicCore::load(library).unwrap();
    let cancel = Cancellation::new();
    let mut driver = planner_execution::driver::Driver::connect(
        &mut api,
        &spec,
        &prepared,
        &Session(true),
        &cancel,
    )
    .unwrap();
    assert!(!driver.core_capabilities().patched_core);
    use planner_execution::evidence::TaskGoal;
    for (name, params, goal) in [
        ("StartUp", json!({}), TaskGoal::Ordinary),
        ("Infrast", json!({}), TaskGoal::Ordinary),
        ("Infrast", json!({"replenish":true}), TaskGoal::Ordinary),
        ("Fight", json!({"stone":0}), TaskGoal::Fight),
        (
            "Fight",
            json!({"stage":"Annihilation","stone":0}),
            TaskGoal::Annihilation {
                stage: "Annihilation".into(),
            },
        ),
        ("Mall", json!({}), TaskGoal::Ordinary),
        ("Recruit", json!({}), TaskGoal::Ordinary),
        ("Award", json!({}), TaskGoal::Ordinary),
        ("CloseDown", json!({}), TaskGoal::Ordinary),
    ] {
        let observation = driver.perform(Task::new(name, params), name, goal).unwrap();
        let result = driver
            .reducer
            .result_for_task(observation.registration.task_id)
            .unwrap();
        assert_eq!(
            result.status,
            BusinessStatus::Succeeded,
            "{name}: {}",
            result.reason
        );
    }
}

#[test]
fn shared_login_uses_native_startup_result_before_submitting_business() {
    let _lock = core_lock();
    for (scenario, success) in [("login_receipt", true), ("failed", false)] {
        let dir = tempfile::tempdir().unwrap();
        let mut plan = plan(&[
            (
                "Award",
                json!({"account_name":"6789","fixture_case":scenario}),
            ),
            ("Award", json!({})),
        ]);
        plan.tasks[0].task_type = "StartUp".into();
        let materialized = materialize(
            &AdmittedPlan::freeze(plan).unwrap(),
            dir.path(),
            "login-check",
            &layout(dir.path(), "Official", fixture()),
        )
        .unwrap();
        let request = planner_execution::request::ExecutorRequest::new(
            &spec(dir.path()),
            materialized,
            Default::default(),
        )
        .unwrap();
        let (outcome, _) = planner_execution::engine::execute(
            &mut DynamicCore::load(fixture()).unwrap(),
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        let award = outcome
            .businesses
            .iter()
            .find(|b| b.id == "task:1")
            .unwrap();
        assert_eq!(!award.task_ids.is_empty(), success, "{outcome:#?}");
        assert_eq!(
            outcome
                .ledger
                .iter()
                .any(|e| matches!(e, LedgerEvent::LoginSucceeded { .. })),
            success
        );
        assert_eq!(outcome.status == ExecutionStatus::Finished, success);
    }
}

#[test]
fn shared_schedule_submits_each_accounts_frozen_parameters_to_core() {
    use planner_core::config::workspace::schedule_id;

    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let mut daemon: toml::Table = toml::from_str(DEFAULT_CONFIG).unwrap();
    daemon["core"]["StartUp"]
        .as_table_mut()
        .unwrap()
        .insert("fixture_case".into(), "login_receipt".into());
    daemon["core"]["Recruit"]["times"] = 3.into();
    let docs = Documents {
        daemon: format!(
            "{}\n{}",
            toml::to_string(&daemon).unwrap(),
            r#"
            [[planning.queues]]
            id = "team"
            accounts = ["first", "second"]
            rounds = 1
            [[planning.schedules]]
            id = "rotation"
            enabled = true
            times = ["05:00"]
            emulator = "shared"
            queue = "team"
            members = [{account="first",scheme="daily"}, {account="second",scheme="daily"}]
        "#
        ),
        accounts: [
            (
                "first".into(),
                r#"
                name = "first"
                enabled = true
                [core.Recruit]
                times = 2
                preserve_tags = []
                [[schemes]]
                id = "daily"
                tasks = ["recruit"]
                [schemes.core.Recruit]
                times = 0
                level3_recruitment_permit_reserve = 0
            "#
                .into(),
            ),
            (
                "second".into(),
                r#"
                name = "second"
                enabled = true
                [[schemes]]
                id = "daily"
                tasks = ["recruit"]
                [schemes.core.StartUp]
                account_name = "3333"
            "#
                .into(),
            ),
        ]
        .into(),
    };
    let config = docs.compile(&dir.path().join("config.toml")).unwrap();
    let layout = layout(dir.path(), "Official", fixture());
    let queue = &config.queues[0];
    assert_eq!(queue.route.emulator, "shared");
    let expected = [
        ("first", "1111", 0, 0, json!([])),
        ("second", "3333", 3, 50, json!(["支援机械"])),
    ];
    assert_eq!(queue.members.len(), expected.len());
    for (member, (account, login, times, reserve, tags)) in queue.members.iter().zip(expected) {
        assert_eq!(member.profile, account);
        let id = schedule_id(account, &member.schedule);
        let schedule = config.schedules.iter().find(|s| s.id == id).unwrap();
        let mut plan = daily::build_daily_plan(
            schedule,
            2000,
            &FrozenSources::default(),
            DailyInputs::default(),
        )
        .unwrap();
        // Daemon preparation provides the visible login before native overrides.
        plan.tasks[0]
            .params
            .insert("account_name".into(), json!("1111"));
        let frozen = serde_json::to_vec(&AdmittedPlan::freeze(plan).unwrap()).unwrap();
        let prepared = materialize(
            &serde_json::from_slice(&frozen).unwrap(),
            dir.path(),
            account,
            &layout,
        )
        .unwrap();
        let request = planner_execution::request::ExecutorRequest::new(
            &spec(dir.path()),
            prepared,
            Default::default(),
        )
        .unwrap();
        let (outcome, _) = planner_execution::engine::execute(
            &mut DynamicCore::load(fixture()).unwrap(),
            &request,
            &Session(true),
            &Cancellation::new(),
        )
        .unwrap();
        assert_eq!(
            outcome.status,
            ExecutionStatus::Finished,
            "{account}: {outcome:#?}"
        );
        let trace =
            fs::read_to_string(request.prepared.root.join("core-fixture-trace.txt")).unwrap();
        let tasks: Vec<Value> = trace
            .lines()
            .filter_map(|l| l.strip_prefix("append:"))
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(tasks.len(), 3);
        assert_eq!(tasks[0]["account_name"], login);
        assert_eq!(tasks[0]["start_game_enabled"], true);
        assert_eq!(tasks[1]["times"], times);
        assert_eq!(tasks[1]["level3_recruitment_permit_reserve"], reserve);
        assert_eq!(tasks[1]["preserve_tags"], tags);
        assert_eq!(tasks[2]["client_type"], "Official");
    }
}
