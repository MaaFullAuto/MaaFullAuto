//! Ignored public dependency preparation: never discovers or connects an emulator.
#![cfg(windows)]
use planner_daemon::{Result, activity_state, logging, retention};
use planner_runtime::cancellation::Cancellation;
#[allow(dead_code)]
#[path = "../src/maintenance.rs"]
mod maintenance;
use maintenance::{
    Adapters, Barriers, Context, NativeReadiness, ReadinessNotice, Request, Response,
};
mod public_probe;
use planner_core::config::Snapshot;
use std::path::PathBuf;
struct NoGame;
impl Barriers for NoGame {
    fn before_install(&self, _: &planner_runtime::game_update::InstallNotice) -> Result<()> {
        panic!("runtime smoke must never install an APK")
    }
    fn before_readiness(&self, _: &ReadinessNotice) -> Result<()> {
        panic!("runtime smoke must never launch a game worker")
    }
}
#[test]
#[ignore = "explicit bounded official Core/resource/hot-update download and isolated DLL version probe"]
fn official_runtime_preparation_without_emulator() {
    let root = std::env::var_os("MAA_RUNTIME_SMOKE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("maa-public-runtime-smoke"));
    std::fs::create_dir_all(&root).unwrap();
    let documents = planner_core::config::workspace::Documents {
        daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
        accounts: [(
            "public-smoke-disabled".into(),
            "name='public-smoke-disabled'\nenabled=false\n".into(),
        )]
        .into(),
    };
    let config = Snapshot::parse(&documents.encode().unwrap(), &root.join("config.toml")).unwrap();
    let context = Context {
        operation_id: "public-runtime-smoke".into(),
        operation_root: root.join("operation"),
        workspace_dir: None,
        active_operation_ids: Default::default(),
        cache_directory: config.config.maa_core.directory.join("cache"),
        snapshot_roots: vec![config.config.maa_core.directory.join("snapshots")],
        protection_paths: vec![root.clone()],
        apk_exclusions: Default::default(),
    };
    let worker = PathBuf::from(
        std::env::var_os("MAA_WORKER_EXE").expect("build planner-worker and set MAA_WORKER_EXE"),
    );
    assert!(worker.is_file(), "explicit native worker must exist");
    let client = planner_runtime::http::PublicClient::new().unwrap();
    let archives = public_probe::RecordedHttp {
        inner: planner_runtime::snapshots::PublicHttp::new().unwrap(),
        root: root.join("public-archives"),
    };
    let probe = public_probe::DiagnosticProbe {
        worker: worker.clone(),
        root: root.join("probe-logs"),
    };
    let readiness = NativeReadiness { executable: worker };
    let now = || chrono::Utc::now().timestamp();
    let adapters = Adapters {
        client: &client,
        archives: &archives,
        probe: &probe,
        exporter: &planner_assets::NativeExporter,
        readiness: &readiness,
        now: &now,
    };
    println!(
        "starting bounded official runtime.prepare; root={}",
        root.display()
    );
    let outcome = maintenance::execute_with::<
        planner_runtime::process::NativeRunner,
        planner_runtime::mumu::NativeSessions,
    >(
        &Request::RuntimePrepare,
        &config,
        &context,
        &Cancellation::new(),
        &NoGame,
        None,
        &adapters,
    )
    .unwrap();
    assert!(outcome.succeeded());
    let Response::Runtime(report) = &outcome.response else {
        panic!("wrong public smoke result")
    };
    assert_eq!(outcome.pins.len(), 3);
    assert_eq!(report.resources.len(), 3);
    println!(
        "official runtime prepared: {}",
        serde_json::to_string(report).unwrap()
    );
}

#[test]
#[ignore = "explicit isolated official DLL loader diagnostic from retained public archive"]
fn official_dll_loader_diagnostic() {
    let root = std::env::var_os("MAA_RUNTIME_SMOKE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("maa-public-runtime-smoke"));
    public_probe::inspect_native_imports(&root).unwrap();
}
