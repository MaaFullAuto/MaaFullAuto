#![cfg(windows)]
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    Error, Result,
    core::{self, DynamicCore, RunSpec, Task, TransportOutcome},
    mumu::{self, MuMu, SessionProbe},
    process::{Invocation, Output, ProcessRunner},
    snapshots::{self, CoreProbe, Http, Kind, SnapshotStore},
    worker::{Event, Worker},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

struct Session(bool);
impl SessionProbe for Session {
    fn check(&self, _: &Path, _: u32) -> Result<()> {
        if self.0 {
            Ok(())
        } else {
            Err(Error::Runtime("different Windows session".into()))
        }
    }
}
fn make_spec(root: &Path, library: &Path) -> RunSpec {
    RunSpec {
        attempt_id: "fixture".into(),
        library: library.into(),
        expected_core_version: "6.1.2".into(),
        resources: vec![root.join("resource")],
        work_dir: root.join("private"),
        callbacks: root.join("private/callbacks.jsonl"),
        transport: planner_runtime::device::CoreTransport::mumu12(root.join("mumu"), 1),
        adb: root.join("adb.exe"),
        address: "127.0.0.1:5555".into(),
        touch_mode: "MiniTouch".into(),
        client_type: "Official".into(),
        tasks: vec![Task {
            name: "Award".into(),
            params: json!({}),
        }],
        core: Default::default(),
        ocr: None,
        instance_options: BTreeMap::new(),
        execution_timeout_seconds: 10,
    }
}
fn fixtures() -> &'static (PathBuf, PathBuf) {
    static FIXTURES: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    FIXTURES.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap().keep();
        // Windows source archives use a fresh path on every run; Cargo may reuse this binary.
        // Embed fixtures so cached tests never depend on a source directory already removed.
        let source = dir.join("sources");
        fs::create_dir(&source).unwrap();
        fs::write(
            source.join("fake_core.c"),
            include_str!("fixtures/fake_core.c"),
        )
        .unwrap();
        fs::write(
            source.join("protocol_worker.c"),
            include_str!("fixtures/protocol_worker.c"),
        )
        .unwrap();
        for (name, dll) in [("fake_core", true), ("protocol_worker", false)] {
            let mut command = std::process::Command::new("cl.exe");
            command.current_dir(&dir).arg("/nologo").arg("/W3");
            if dll {
                command.arg("/LD");
            }
            let output = command
                .arg(source.join(format!("{name}.c")))
                .arg(format!(
                    "/Fe:{}",
                    dir.join(format!("{name}.{}", if dll { "dll" } else { "exe" }))
                        .display()
                ))
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "C fixture compile: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        (dir.join("fake_core.dll"), dir.join("protocol_worker.exe"))
    })
}
// MaaCore has process-global resources. Real execution is isolated; serialize test DLL loads.
fn core_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap()
}
#[test]
fn dynamic_core_c_api_keeps_complete_callbacks_without_business_success_claim() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let spec = make_spec(dir.path(), &fixtures().0);
    let mut core = DynamicCore::load(&spec.library).unwrap();
    let result = core::execute(&mut core, &spec, &Session(true), &Cancellation::new()).unwrap();
    assert!(matches!(result.outcome, TransportOutcome::ChainsCompleted));
    assert!(result.enhanced_screenshot);
    assert_eq!(result.task_ids.len(), 1);
    let events = fs::read_to_string(&spec.callbacks).unwrap();
    assert!(events.contains("preserved"));
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("succeeded")
    );
}
#[test]
fn core_enforces_enhanced_screenshot_and_session_before_tasks() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let mut spec = make_spec(dir.path(), &fixtures().0);
    spec.address = "ordinary".into();
    let mut core = DynamicCore::load(&spec.library).unwrap();
    assert!(
        core::execute(&mut core, &spec, &Session(true), &Cancellation::new())
            .unwrap_err()
            .to_string()
            .contains("enhanced")
    );
    let dir = tempfile::tempdir().unwrap();
    let spec = make_spec(dir.path(), &fixtures().0);
    let mut core = DynamicCore::load(&spec.library).unwrap();
    assert!(core::execute(&mut core, &spec, &Session(false), &Cancellation::new()).is_err());
    assert_eq!(fs::read_to_string(&spec.callbacks).unwrap(), "");
}
#[test]
fn independent_core_errors_continue_but_disconnection_stops_later_tasks() {
    let _lock = core_lock();
    for (task, count) in [("Bad", 2), ("Disconnect", 1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut spec = make_spec(dir.path(), &fixtures().0);
        spec.tasks = vec![
            Task {
                name: task.into(),
                params: json!({}),
            },
            Task {
                name: "Award".into(),
                params: json!({}),
            },
        ];
        let mut core = DynamicCore::load(&spec.library).unwrap();
        let result = core::execute(&mut core, &spec, &Session(true), &Cancellation::new()).unwrap();
        assert_eq!(result.task_ids.len(), count);
        assert!(matches!(result.outcome, TransportOutcome::CoreError));
    }
}
#[test]
fn core_running_cancel_and_timeout_stop_without_fabricating_success() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let mut spec = make_spec(dir.path(), &fixtures().0);
    spec.tasks[0].name = "Slow".into();
    spec.execution_timeout_seconds = 1;
    let mut core = DynamicCore::load(&spec.library).unwrap();
    let result = core::execute(&mut core, &spec, &Session(true), &Cancellation::new()).unwrap();
    assert!(matches!(result.outcome, TransportOutcome::TimedOut));
    let dir = tempfile::tempdir().unwrap();
    let spec = make_spec(dir.path(), &fixtures().0);
    let mut core = DynamicCore::load(&spec.library).unwrap();
    assert!(matches!(
        core::execute(&mut core, &spec, &Session(true), &{
            let cancel = Cancellation::new();
            cancel.cancel();
            cancel
        }),
        Err(Error::Cancelled)
    ));
}
#[test]
fn worker_protocol_owns_exact_process_and_waits_for_admission_then_cancelled_exit() {
    let dir = tempfile::tempdir().unwrap();
    let spec = make_spec(dir.path(), &fixtures().0);
    let mut worker = Worker::spawn(&fixtures().1, &spec, &dir.path().join("worker")).unwrap();
    let identity =
        planner_runtime::worker::read_identity(&dir.path().join("worker"), &spec.attempt_id)
            .unwrap();
    assert_eq!(identity.pid, worker.pid());
    assert!(!identity.created_at.is_empty());
    assert_eq!(
        identity.executable,
        fs::canonicalize(&fixtures().1).unwrap()
    );
    assert!(
        planner_runtime::worker::read_identity(&dir.path().join("worker"), "wrong-attempt")
            .is_err()
    );
    let (notify, notified) = std::sync::mpsc::sync_channel(1);
    worker.set_wake(std::sync::Arc::new(move || {
        let _ = notify.try_send(());
    }));
    assert!(worker.admit(true).is_err());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let events = worker.poll().unwrap();
        if events.iter().any(|e| matches!(e, Event::Ready)) {
            break;
        }
        notified
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .expect("worker must wake its supervisor when a frame is ready");
    }
    worker.admit(true).unwrap();
    worker.cancel().unwrap();
    worker.wait(Duration::from_secs(10)).unwrap();
    assert!(!dir.path().join("worker/protocol.jsonl").exists());
    assert!(
        fs::read_to_string(dir.path().join("worker/worker.log"))
            .unwrap()
            .contains("native stdout")
    );
}
struct Runner {
    outputs: Mutex<VecDeque<(Vec<String>, Vec<u8>)>>,
}
impl ProcessRunner for Runner {
    fn run(&self, call: &Invocation) -> Result<Output> {
        let (expected, stdout) = self
            .outputs
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected command");
        assert_eq!(
            call.args
                .iter()
                .map(|s| s.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            expected
        );
        Ok(Output {
            stdout,
            stderr: vec![],
        })
    }
}
fn info(running: bool) -> Vec<u8> {
    serde_json::to_vec(&json!({"1":{"name":"Alpha","is_process_started":running,"adb_host_ip":"127.0.0.1","adb_port":16416}})).unwrap()
}
#[test]
fn mumu_unique_unicode_casefold_and_index_binding_are_enforced() {
    let instances = mumu::parse_instances(&info(false)).unwrap();
    assert_eq!(
        mumu::match_profiles(&[("a".into(), "aLpHa".into())], &instances).unwrap()["a"].index,
        1
    );
    assert!(
        mumu::match_profiles(
            &[("a".into(), "Alpha".into()), ("b".into(), "alpha".into())],
            &instances
        )
        .is_err()
    );
    let mut duplicates = instances.clone();
    duplicates.push(mumu::Instance {
        index: 2,
        ..instances[0].clone()
    });
    assert!(mumu::match_profiles(&[("a".into(), "alpha".into())], &duplicates).is_err());
    assert!(mumu::parse_instances(br#"{"1":{"name":"x","error_code":5}}"#).is_err());
}
struct FixtureHttp(BTreeMap<String, Vec<u8>>);
impl Http for FixtureHttp {
    fn download(&self, url: &str, out: &mut dyn Write, max: u64) -> Result<u64> {
        let bytes = self
            .0
            .get(url)
            .ok_or_else(|| Error::Runtime(format!("fixture URL unavailable: {url}")))?;
        if bytes.len() as u64 > max {
            return Err(Error::Invalid("budget".into()));
        }
        out.write_all(bytes)?;
        Ok(bytes.len() as u64)
    }
}
fn zip_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}
#[test]
fn safe_zip_denies_path_escape_case_alias_symlink_and_windows_devices() {
    for files in [
        vec![("../bad", b"x".as_slice())],
        vec![
            ("resource/x", b"x".as_slice()),
            ("resource/X", b"y".as_slice()),
        ],
        vec![("x\\bad", b"x".as_slice())],
        vec![("NUL.txt", b"x".as_slice())],
        vec![("a:/bad", b"x".as_slice())],
        vec![("resource/name. ", b"x".as_slice())],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.zip");
        fs::write(&archive, zip_bytes(&files)).unwrap();
        assert!(snapshots::extract_zip(&archive, &dir.path().join("out")).is_err());
        assert!(!dir.path().join("bad").exists());
    }
    let dir = tempfile::tempdir().unwrap();
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .add_symlink("link", "../bad", zip::write::SimpleFileOptions::default())
        .unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    let archive = dir.path().join("a.zip");
    fs::write(&archive, bytes).unwrap();
    assert!(snapshots::extract_zip(&archive, &dir.path().join("out")).is_err());
}
#[test]
fn immutable_snapshots_detect_corruption_and_pins_prevent_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file"), b"old").unwrap();
    let store = SnapshotStore::new(&dir.path().join("store")).unwrap();
    let pin = store.publish_tree(&source, Kind::Resource, None).unwrap();
    let id = pin.snapshot.id.clone();
    assert!(!store.remove_unpinned(&id).unwrap());
    drop(pin);
    let pin = store.pin(&id).unwrap();
    fs::write(pin.snapshot.directory.join("file"), b"corrupt").unwrap();
    assert!(store.pin(&id).is_err());
}
struct Probe(bool);
impl CoreProbe for Probe {
    fn version(&self, _: &Path) -> Result<String> {
        if self.0 {
            Ok("6.1.2".into())
        } else {
            Err(Error::Runtime("cannot load latest Core".into()))
        }
    }
}
fn release_http() -> FixtureHttp {
    let archive = zip_bytes(&[
        ("MaaCore.dll", b"fixture"),
        (
            "resource/version.json",
            br#"{"last_updated":"2026-09-01 00:00:00.000"}"#,
        ),
    ]);
    let url = "https://github.com/MaaAssistantArknights/MaaAssistantArknights/releases/download/v6.1.2/MAA-v6.1.2-win-x64.zip";
    let release = json!({"draft":false,"prerelease":false,"tag_name":"v6.1.2","assets":[{"name":"MAA-v6.1.2-win-x64.zip","size":archive.len(),"browser_download_url":url}]});
    FixtureHttp(BTreeMap::from([
        (
            snapshots::RELEASE_URL.into(),
            serde_json::to_vec(&release).unwrap(),
        ),
        (url.into(), archive),
    ]))
}
#[test]
fn latest_core_install_verifies_before_publication_and_does_not_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let store = SnapshotStore::new(dir.path()).unwrap();
    let http = release_http();
    let pin = store.prepare_latest_core(&http, &Probe(true)).unwrap();
    assert!(
        pin.snapshot
            .directory
            .join("data/lib/MaaCore.dll")
            .is_file()
    );
    assert!(
        pin.snapshot
            .directory
            .join("data/resource/version.json")
            .is_file()
    );
    assert_eq!(pin.snapshot.core_version.as_deref(), Some("6.1.2"));
    assert!(store.prepare_latest_core(&http, &Probe(false)).is_err());
}
#[test]
fn latest_core_reuses_only_a_verified_matching_release_archive() {
    let dir = tempfile::tempdir().unwrap();
    let store = SnapshotStore::new(dir.path()).unwrap();
    let mut http = release_http();
    let metadata = snapshots::RELEASE_URL;
    let mut release: serde_json::Value = serde_json::from_slice(&http.0[metadata]).unwrap();
    let url = release["assets"][0]["browser_download_url"]
        .as_str()
        .unwrap()
        .to_owned();
    release["assets"][0]["digest"] = json!(format!("sha256:{:x}", Sha256::digest(&http.0[&url])));
    http.0
        .insert(metadata.into(), serde_json::to_vec(&release).unwrap());
    let pin = store.prepare_latest_core(&http, &Probe(true)).unwrap();
    let metadata_only = FixtureHttp(BTreeMap::from([(
        metadata.into(),
        http.0[metadata].clone(),
    )]));
    let reused = store
        .prepare_latest_core(&metadata_only, &Probe(false))
        .unwrap();
    assert_eq!(reused.snapshot.id, pin.snapshot.id);

    let receipt = dir
        .path()
        .join(format!(".core-{:x}.ref", Sha256::digest(&http.0[&url])));
    fs::remove_file(&receipt).unwrap();
    assert_eq!(
        store
            .prepare_latest_core(&metadata_only, &Probe(true))
            .unwrap()
            .snapshot
            .id,
        pin.snapshot.id
    );
    fs::write(&receipt, &pin.snapshot.id).unwrap();

    release["assets"][0]["digest"] = json!(format!("sha256:{}", "a".repeat(64)));
    let changed = FixtureHttp(BTreeMap::from([(
        metadata.into(),
        serde_json::to_vec(&release).unwrap(),
    )]));
    assert!(store.prepare_latest_core(&changed, &Probe(true)).is_err());

    fs::write(
        pin.snapshot.directory.join("data/lib/MaaCore.dll"),
        b"damaged",
    )
    .unwrap();
    assert!(
        store
            .prepare_latest_core(&metadata_only, &Probe(true))
            .is_err()
    );
}
#[test]
fn incremental_resource_merge_preserves_base_and_fails_atomically_on_torn_version() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    fs::create_dir(&base).unwrap();
    let old = br#"{"last_updated":"2026-09-01 00:00:00.000"}"#;
    let latest = br#"{"last_updated":"2026-09-02 00:00:00.000"}"#;
    fs::write(base.join("version.json"), old).unwrap();
    fs::write(base.join("keep"), b"keep").unwrap();
    let store = SnapshotStore::new(&dir.path().join("store")).unwrap();
    let http = FixtureHttp(BTreeMap::from([
        ("version".into(), latest.to_vec()),
        (
            "archive".into(),
            zip_bytes(&[
                ("MaaResource-main/resource/version.json", latest),
                ("MaaResource-main/resource/new", b"new"),
            ]),
        ),
    ]));
    let pin = store
        .update_resources(
            &base,
            &http,
            "version",
            "archive",
            "MaaResource-main/resource",
        )
        .unwrap();
    assert_eq!(
        fs::read(pin.snapshot.directory.join("resource/keep")).unwrap(),
        b"keep"
    );
    assert_eq!(fs::read(base.join("version.json")).unwrap(), old);
    assert!(!base.join("new").exists());
    let metadata_only = FixtureHttp(BTreeMap::from([("version".into(), latest.to_vec())]));
    let update = |http: &FixtureHttp| {
        store.update_resources(
            &base,
            http,
            "version",
            "archive",
            "MaaResource-main/resource",
        )
    };
    assert_eq!(update(&metadata_only).unwrap().snapshot.id, pin.snapshot.id);
    fs::write(base.join("keep"), b"changed base").unwrap();
    assert!(update(&metadata_only).is_err());
    fs::write(base.join("keep"), b"keep").unwrap();
    let http = FixtureHttp(BTreeMap::from([
        (
            "version".into(),
            br#"{"last_updated":"2026-09-03 00:00:00.000"}"#.to_vec(),
        ),
        (
            "archive".into(),
            zip_bytes(&[("MaaResource-main/resource/version.json", old)]),
        ),
    ]));
    assert!(
        store
            .update_resources(
                &base,
                &http,
                "version",
                "archive",
                "MaaResource-main/resource"
            )
            .is_err()
    );
    assert_eq!(fs::read(base.join("version.json")).unwrap(), old);
}
#[test]
fn hot_update_is_complete_fixed_document_set_or_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = SnapshotStore::new(dir.path()).unwrap();
    let mut http = FixtureHttp(
        snapshots::NAV_FILES
            .iter()
            .map(|name| (format!("https://fixture/{name}"), b"{}".to_vec()))
            .collect(),
    );
    let pin = store.prepare_hot_update(&http, "https://fixture").unwrap();
    for name in snapshots::NAV_FILES {
        assert!(pin.snapshot.directory.join(name).is_file());
    }
    http.0.remove("https://fixture/resource/tasks.json");
    assert!(store.prepare_hot_update(&http, "https://fixture").is_err());
}

#[test]
fn stopped_mumu_returns_not_running_and_never_issues_lifecycle_commands() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("nx_main")).unwrap();
    for name in ["MuMuManager.exe", "adb.exe"] {
        fs::write(dir.path().join("nx_main").join(name), b"fixture").unwrap();
    }
    let data =
        br#"{"1":{"name":"Alpha","is_process_started":false,"adb_host_ip":"","adb_port":0}}"#
            .to_vec();
    let instance = mumu::parse_instances(&data).unwrap().remove(0);
    assert!(instance.address.is_none());
    let runner = Runner {
        outputs: Mutex::new(VecDeque::from([(
            vec!["info".into(), "-v".into(), "all".into()],
            data,
        )])),
    };
    let mumu = MuMu::discover(dir.path().into(), runner, Session(true)).unwrap();
    assert!(
        mumu.wait_ready(
            &instance,
            &Cancellation::new(),
            Duration::from_secs(1),
            Duration::ZERO
        )
        .is_err()
    );
    assert!(mumu.runner.outputs.lock().unwrap().is_empty());
}
#[test]
fn native_process_runner_bounds_output_and_deadlines() {
    use planner_runtime::process::{NativeRunner, invocation};
    let command = Path::new("powershell.exe");
    let call = invocation(
        command,
        &["-NonInteractive", "-Command", "Write-Output 'fixture'"],
        Duration::from_secs(10),
    );
    assert!(String::from_utf8_lossy(&NativeRunner.run(&call).unwrap().stdout).contains("fixture"));
    let mut call = invocation(
        command,
        &["-NonInteractive", "-Command", "Start-Sleep -Seconds 10"],
        Duration::from_millis(50),
    );
    assert!(NativeRunner.run(&call).is_err());
    call.args = ["-NonInteractive", "-Command", "Write-Output ('x' * 100000)"]
        .iter()
        .map(|v| (*v).into())
        .collect();
    call.timeout = Duration::from_secs(10);
    call.max_output = 10;
    assert!(NativeRunner.run(&call).is_err());
}
#[test]
fn real_worker_binary_probes_fake_dll_without_connecting_any_device() {
    let _lock = core_lock();
    let probe = snapshots::WorkerProbe {
        executable: PathBuf::from(env!("CARGO_BIN_EXE_planner-worker")),
        runner: planner_runtime::process::NativeRunner,
    };
    assert_eq!(probe.version(&fixtures().0).unwrap(), "v6.1.2");
}
#[test]
fn cancellation_during_native_core_run_stops_and_preserves_callback_evidence() {
    let _lock = core_lock();
    let dir = tempfile::tempdir().unwrap();
    let mut spec = make_spec(dir.path(), &fixtures().0);
    spec.tasks[0].name = "Slow".into();
    let cancel = Cancellation::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            cancel.cancel();
        });
        let mut core = DynamicCore::load(&spec.library).unwrap();
        let report = core::execute(&mut core, &spec, &Session(true), &cancel).unwrap();
        assert!(matches!(report.outcome, TransportOutcome::Cancelled));
        assert!(report.callback_count > 0);
    });
}

#[test]
fn worker_parent_eof_requests_stop_and_retains_terminal_report() {
    let dir = tempfile::tempdir().unwrap();
    let spec = make_spec(dir.path(), &fixtures().0);
    let mut worker = Worker::spawn(&fixtures().1, &spec, &dir.path().join("worker")).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if worker
            .poll()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::Ready))
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    worker.admit(true).unwrap();
    worker.close_control();
    worker.wait(Duration::from_secs(10)).unwrap();
    assert!(matches!(
        worker.report().unwrap().outcome,
        TransportOutcome::Cancelled
    ));
}

#[test]
fn mumu_ready_cancel_and_session_failure_issue_no_lifecycle_commands() {
    for (ready, cancelled) in [(true, false), (false, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("nx_main")).unwrap();
        for name in ["MuMuManager.exe", "adb.exe"] {
            fs::write(dir.path().join("nx_main").join(name), b"fixture").unwrap();
        }
        let mut outputs = VecDeque::new();
        let mut push = |args: &[&str], data: Vec<u8>| {
            outputs.push_back((args.iter().map(|s| s.to_string()).collect(), data))
        };
        if !cancelled {
            push(&["info", "-v", "all"], info(true));
            push(&["info", "-v", "all"], info(true));
            if ready {
                push(&["connect", "127.0.0.1:16416"], vec![]);
                push(
                    &[
                        "-s",
                        "127.0.0.1:16416",
                        "shell",
                        "getprop",
                        "sys.boot_completed",
                    ],
                    b"1".to_vec(),
                );
            }
        }
        let mumu = MuMu::discover(
            dir.path().into(),
            Runner {
                outputs: Mutex::new(outputs),
            },
            Session(ready),
        )
        .unwrap();
        let instance = mumu::parse_instances(&info(true)).unwrap().remove(0);
        let result = mumu.wait_ready(
            &instance,
            &{
                let cancel = Cancellation::new();
                if cancelled {
                    cancel.cancel();
                }
                cancel
            },
            Duration::from_secs(1),
            Duration::ZERO,
        );
        if ready && !cancelled {
            assert_eq!(result.unwrap().index, 1);
        } else {
            assert!(result.is_err());
        }
        assert!(mumu.runner.outputs.lock().unwrap().is_empty());
    }
}

#[test]
fn mumu_location_deduplicates_metadata_and_refuses_missing_or_ambiguous_installations() {
    use planner_runtime::mumu::{locate_root, select_root};
    let root = tempfile::tempdir().unwrap();
    let first = root.path().join("first");
    let second = root.path().join("second");
    for path in [&first, &second] {
        std::fs::create_dir_all(path.join("nx_main")).unwrap();
        for name in ["MuMuManager.exe", "adb.exe"] {
            std::fs::write(
                path.join("nx_main").join(name),
                "fixture only; never execute",
            )
            .unwrap();
        }
    }
    assert_eq!(locate_root(Some(&first)).unwrap(), first);
    assert_eq!(
        select_root([first.clone(), first.join("."), root.path().join("missing")]).unwrap(),
        std::fs::canonicalize(&first).unwrap()
    );
    assert!(select_root([first.clone(), second]).is_err());
    assert!(locate_root(Some(&root.path().join("missing"))).is_err());
    assert!(select_root(Vec::new()).is_err());
}

#[test]
fn core_dll_loader_normalizes_mixed_paths_and_rejects_relative_or_reparse_inputs() {
    use planner_runtime::core::CoreApi;
    let _guard = core_lock();
    let dll = &fixtures().0;
    let native = dll.clone();
    let mixed = PathBuf::from(format!(
        "{}/{}",
        dll.parent().unwrap().display(),
        dll.file_name().unwrap().to_string_lossy()
    ));
    let canonical = fs::canonicalize(dll).unwrap();
    for path in [native, mixed, canonical] {
        let core = DynamicCore::load(&path).unwrap();
        assert_eq!(core.version().unwrap(), "v6.1.2");
    }
    assert!(DynamicCore::load(Path::new("fake_core.dll")).is_err());
    let root = tempfile::tempdir().unwrap();
    let link = root.path().join("链接 alias");
    let script = root.path().join("link.ps1");
    fs::write(&script,r#"param([string]$source,[string]$dest)
$ErrorActionPreference='Stop'
if (!('NativeLinks' -as [type])) {
Add-Type @'
using System.Runtime.InteropServices;
public static class NativeLinks {
 [DllImport("kernel32.dll", EntryPoint="CreateSymbolicLinkW", CharSet=CharSet.Unicode, SetLastError=true)]
 [return: MarshalAs(UnmanagedType.I1)]
 public static extern bool CreateSymbolicLink(string source, string dest, uint flags);
}
'@
}
if (![NativeLinks]::CreateSymbolicLink($source,$dest,3)) {
 # A junction is also a reparse point and does not require Developer Mode.
 New-Item -ItemType Junction -Path $source -Target $dest | Out-Null
}
"#).unwrap();
    let status = std::process::Command::new("powershell.exe")
        .args(["-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg(&link)
        .arg(dll.parent().unwrap())
        .status()
        .unwrap();
    assert!(status.success());
    assert!(DynamicCore::load(&link.join(dll.file_name().unwrap())).is_err());
}

#[test]
fn core_instance_is_destroyed_without_unloading_the_worker_module() {
    let _lock = core_lock();
    let library = fixtures().0.parent().unwrap().join("module-lifetime.dll");
    fs::copy(&fixtures().0, &library).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let spec = make_spec(dir.path(), &library);
    let mut api = DynamicCore::load(&library).unwrap();
    let report = core::execute(&mut api, &spec, &Session(true), &Cancellation::new()).unwrap();
    assert!(matches!(report.outcome, TransportOutcome::ChainsCompleted));
    drop(api);
    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "GetModuleHandleW"]
        fn get_module_handle(name: *const u16) -> *mut std::ffi::c_void;
    }
    let name: Vec<u16> = "module-lifetime.dll"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    assert!(
        !unsafe { get_module_handle(name.as_ptr()) }.is_null(),
        "worker must retain Core until process exit to avoid OCR DLL-unload deadlocks"
    );
    let module = unsafe { libloading::Library::new(&library) }.unwrap();
    let alive = unsafe { module.get::<unsafe extern "C" fn() -> u8>(b"AsstProbeAlive\0") }.unwrap();
    assert_eq!(
        unsafe { alive() },
        0,
        "Core instance must still be destroyed and callbacks quiesced"
    );
}
