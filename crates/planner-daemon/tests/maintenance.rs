#![allow(dead_code)]
mod support;
use planner_daemon::Result;
use planner_daemon::maintenance;
use planner_runtime::cancellation::Cancellation;
#[test]
fn typed_request_parser_rejects_unknown_actions_and_parameters() {
    assert!(maintenance::Request::from_method("unknown", serde_json::json!({})).is_err());
    assert!(
        maintenance::Request::from_method(
            "runtime.ensure",
            serde_json::json!({"arbitrary_url":"https://example.com"})
        )
        .is_err()
    );
    assert!(maintenance::Request::from_method("runtime.ensure", serde_json::json!({})).is_ok());
}

use maintenance::*;
use planner_core::config::Snapshot;
use planner_runtime::{
    apk::ApkInfo,
    core::{RunReport, TransportOutcome},
    http::{Client, Request as HttpRequest, Response as HttpResponse},
    mumu::{MuMu, SessionProbe},
    process::{Invocation, Output, ProcessRunner},
    snapshots::{CoreProbe, Http},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
const VERSION: &str = "https://raw.githubusercontent.com/MaaAssistantArknights/MaaResource/main/resource/version.json";
const ARCHIVE: &str =
    "https://github.com/MaaAssistantArknights/MaaResource/archive/refs/heads/main.zip";
fn zipped(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
    for (name, data) in files {
        z.start_file(
            *name,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        z.write_all(data).unwrap();
    }
    z.finish().unwrap().into_inner()
}
struct HttpFixture {
    bodies: Mutex<BTreeMap<String, Vec<u8>>>,
    calls: Mutex<Vec<String>>,
    apk: Vec<u8>,
}
impl HttpFixture {
    fn new() -> Self {
        let h = Self {
            bodies: Mutex::new(BTreeMap::new()),
            calls: Mutex::new(vec![]),
            apk: apk_bytes(),
        };
        let old = br#"{"last_updated":"2026-11-13 00:00:00.000"}"#;
        let core = zipped(&[
            ("MaaCore.dll", b"fake verified DLL"),
            ("resource/version.json", old),
            ("resource/retained.png", b"old incremental asset"),
        ]);
        let url = "https://github.com/MaaAssistantArknights/MaaAssistantArknights/releases/download/v6.22.0/MAA-v6.22.0-win-x64.zip";
        h.put(planner_runtime::snapshots::RELEASE_URL,json!({"draft":false,"prerelease":false,"tag_name":"v6.22.0","assets":[{"name":"MAA-v6.22.0-win-x64.zip","size":core.len(),"browser_download_url":url}]}));
        h.bytes(url, core);
        let patched_core = zipped(&[("MaaCore.dll", b"fake patched DLL")]);
        let patched_url = "https://github.com/MaaFullAuto/MaaCore-Patches/releases/download/v6.22.0-patches.9/MaaCore-custom-win-x64.zip";
        h.put(planner_runtime::snapshots::PATCHED_RELEASE_URL,json!({"draft":false,"prerelease":false,"tag_name":"v6.22.0-patches.9","assets":[{"name":"MaaCore-custom-win-x64.zip","size":patched_core.len(),"browser_download_url":patched_url}]}));
        h.bytes(patched_url, patched_core);
        h.put(VERSION, json!({"last_updated":"2026-11-14 00:00:00.000"}));
        h.bytes(
            ARCHIVE,
            zipped(&[
                (
                    "MaaResource-main/resource/version.json",
                    br#"{"last_updated":"2026-11-14 00:00:00.000"}"#,
                ),
                ("MaaResource-main/resource/new.png", b"delta"),
            ]),
        );
        for name in planner_runtime::snapshots::NAV_FILES {
            h.put(&format!("https://api.maa.plus/MaaAssistantArknights/api/{name}"),if *name=="gui/StageActivityV2.json"{json!({"Official":{"sideStoryStage":{},"resourceCollection":null,"miniGame":[]}})}else{json!({})});
        }
        let commit = "a".repeat(40);
        h.put(
            "https://api.github.com/repos/ArknightsAssets/ArknightsGamedata/git/ref/heads/master",
            json!({"object":{"type":"commit","sha":commit}}),
        );
        for (name, table) in [
            ("stage_table", json!({"stages":{}})),
            ("zone_table", json!({"zones":{}})),
            (
                "activity_table",
                json!({"basicInfo":{},"zoneToActivity":{}}),
            ),
            ("campaign_table", json!({})),
            ("building_data", json!({})),
            ("item_table", json!({})),
        ] {
            h.put(&format!("https://raw.githubusercontent.com/ArknightsAssets/ArknightsGamedata/{commit}/cn/gamedata/excel/{name}.json"),table);
        }
        h
    }
    fn bytes(&self, url: &str, data: Vec<u8>) {
        self.bodies.lock().unwrap().insert(url.into(), data);
    }
    fn put(&self, url: &str, value: Value) {
        self.bytes(url, serde_json::to_vec(&value).unwrap());
    }
}
impl Client for HttpFixture {
    fn send(&self, r: &HttpRequest) -> planner_runtime::Result<HttpResponse> {
        self.calls.lock().unwrap().push(r.url.clone());
        if r.url == planner_runtime::game_update::LATEST_URL {
            return Ok(HttpResponse {
                status: 200,
                url: "https://ak.hycdn.cn/fixture.apk".into(),
                headers: BTreeMap::new(),
                body: vec![],
            });
        }
        if r.url == "https://ak.hycdn.cn/fixture.apk" {
            if let Some(range) = r.headers.get("Range") {
                let (a, b) = range
                    .strip_prefix("bytes=")
                    .unwrap()
                    .split_once('-')
                    .unwrap();
                let n = b.parse::<usize>().unwrap();
                let (a, b) = if a.is_empty() {
                    (self.apk.len().saturating_sub(n), self.apk.len() - 1)
                } else {
                    (a.parse::<usize>().unwrap(), n.min(self.apk.len() - 1))
                };
                return Ok(HttpResponse {
                    status: 206,
                    url: r.url.clone(),
                    headers: BTreeMap::from([
                        (
                            "Content-Range".into(),
                            format!("bytes {a}-{b}/{}", self.apk.len()),
                        ),
                        ("ETag".into(), "fixed".into()),
                    ]),
                    body: self.apk[a..=b].to_vec(),
                });
            }
            return Ok(HttpResponse {
                status: 200,
                url: r.url.clone(),
                headers: BTreeMap::from([("Content-Length".into(), self.apk.len().to_string())]),
                body: if r.headers_only {
                    vec![]
                } else {
                    self.apk.clone()
                },
            });
        }
        let body = self
            .bodies
            .lock()
            .unwrap()
            .get(&r.url)
            .unwrap_or_else(|| panic!("unexpected HTTP {}", r.url))
            .clone();
        assert!(body.len() as u64 <= r.max_body);
        Ok(HttpResponse {
            status: 200,
            url: r.url.clone(),
            headers: BTreeMap::new(),
            body,
        })
    }
}
impl Http for HttpFixture {
    fn download(&self, url: &str, out: &mut dyn Write, max: u64) -> planner_runtime::Result<u64> {
        self.calls.lock().unwrap().push(url.into());
        let bytes = self
            .bodies
            .lock()
            .unwrap()
            .get(url)
            .unwrap_or_else(|| panic!("unexpected snapshot HTTP {url}"))
            .clone();
        assert!(bytes.len() as u64 <= max);
        out.write_all(&bytes)?;
        Ok(bytes.len() as u64)
    }
}
struct Probe;
impl CoreProbe for Probe {
    fn version(&self, library: &Path) -> planner_runtime::Result<String> {
        match fs::read(library)?.as_slice() {
            b"fake verified DLL" => Ok("6.22.0".into()),
            b"fake patched DLL" => Ok("6.22.0+patches.9".into()),
            other => panic!("unexpected fixture DLL bytes: {:?}", other),
        }
    }
}
struct Sessions;
impl SessionProbe for Sessions {
    fn check(&self, _: &Path, _: u32) -> planner_runtime::Result<()> {
        Ok(())
    }
}
struct Adb {
    uncertain_install: bool,
    installed: AtomicBool,
    calls: Mutex<Vec<Vec<String>>>,
    running: bool,
    launcher: &'static str,
    launch_result: &'static str,
}
impl ProcessRunner for Adb {
    fn run(&self, call: &Invocation) -> planner_runtime::Result<Output> {
        let args = call
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        self.calls.lock().unwrap().push(args.clone());
        let text = if call.executable.file_name().unwrap() == "MuMuManager.exe" {
            assert_eq!(args, ["info", "-v", "all"]);
            json!({"0":{"name":"one","is_process_started":self.running,"error_code":0,"adb_host_ip":"127.0.0.1","adb_port":16384}}).to_string()
        } else if args[0] == "connect" {
            "connected".into()
        } else {
            match args[2..]
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["shell", "getprop", "sys.boot_completed"] => "1".into(),
                ["shell", "dumpsys", "package", _] => if self.installed.load(Ordering::Acquire) {
                    "versionCode=200\nversionName=2.7.91"
                } else {
                    "versionCode=100\nversionName=2.7.80"
                }
                .into(),
                ["shell", "am", "force-stop", _] => "".into(),
                ["install", "-r", _] => {
                    if self.uncertain_install {
                        return Err(planner_runtime::Error::Runtime(
                            "fixture timeout after invocation".into(),
                        ));
                    }
                    self.installed.store(true, Ordering::Release);
                    "Success".into()
                }
                [
                    "shell",
                    "cmd",
                    "package",
                    "resolve-activity",
                    "--brief",
                    "-a",
                    "android.intent.action.MAIN",
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "-p",
                    "com.hypergryph.arknights",
                ] => self.launcher.into(),
                [
                    "shell",
                    "am",
                    "start",
                    "-W",
                    "-a",
                    "android.intent.action.MAIN",
                    "-c",
                    "android.intent.category.LAUNCHER",
                    "-n",
                    "'com.hypergryph.arknights/com.u8.sdk.U8UnityContext'",
                ] => self.launch_result.into(),
                ["shell", "am", "start", ..] => "Error: unable to resolve implicit intent".into(),
                _ => panic!("unexpected ADB {args:?}"),
            }
        };
        Ok(Output {
            stdout: text.into_bytes(),
            stderr: vec![],
        })
    }
}
fn mumu(root: &Path, running: bool) -> MuMu<Adb, Sessions> {
    fs::create_dir_all(root.join("nx_main")).unwrap();
    for name in ["MuMuManager.exe", "adb.exe"] {
        fs::write(root.join("nx_main").join(name), b"fixture").unwrap();
    }
    MuMu::discover(
        root.into(),
        Adb {
            uncertain_install: false,
            installed: AtomicBool::new(false),
            calls: Mutex::new(vec![]),
            running,
            launcher: "priority=0 isDefault=false\r\ncom.hypergryph.arknights/com.u8.sdk.U8UnityContext\r\n",
            launch_result: "Status: ok\r\n",
        },
        Sessions,
    )
    .unwrap()
}
fn configured(root: &Path) -> Snapshot {
    let documents = planner_core::config::workspace::Documents {
        daemon: support::daemon_config(
            "core_mode='official'\nmumu='mumu'\nruntime_directory='data/runtime'\ncleanup=true",
        ),
        accounts: [(
            "a".into(),
            "name='a'\nemulator='one'\nenabled=true\n".into(),
        )]
        .into(),
    };
    let mut snapshot =
        Snapshot::parse(&documents.encode().unwrap(), &root.join("config.toml")).unwrap();
    snapshot.config.game_update.poll_interval = 10;
    snapshot.config.game_update.resource_timeout = 60;
    snapshot
}
fn context(root: &Path) -> Context {
    Context {
        operation_id: "fixture-op".into(),
        operation_root: root.join("operation"),
        workspace_dir: None,
        active_operation_ids: Default::default(),
        cache_directory: root.join("data/runtime/cache"),
        snapshot_roots: vec![],
        protection_paths: vec![root.join("operation")],
        apk_exclusions: Default::default(),
    }
}
struct Fence {
    installs: AtomicUsize,
    readiness: AtomicUsize,
    reject_install: bool,
    reject_readiness: bool,
}
impl Fence {
    fn new() -> Self {
        Self {
            installs: AtomicUsize::new(0),
            readiness: AtomicUsize::new(0),
            reject_install: false,
            reject_readiness: false,
        }
    }
}
impl Barriers for Fence {
    fn before_worker_admission(&self, _notice: &ReadinessNotice) -> Result<()> {
        Ok(())
    }
    fn before_install(&self, notice: &planner_runtime::game_update::InstallNotice) -> Result<()> {
        assert_eq!(notice.profile, "a");
        self.installs.fetch_add(1, Ordering::SeqCst);
        if self.reject_install {
            return Err("durable install write failed".into());
        }
        Ok(())
    }
    fn before_readiness(&self, notice: &ReadinessNotice) -> Result<()> {
        assert_eq!(notice.operation_id, "fixture-op");
        assert_eq!(
            notice.spec.attempt_id,
            format!("fixture-op-ready-{}", notice.ordinal)
        );
        assert!(
            notice
                .worker_root
                .ends_with(format!("resource-ready-{}/worker", notice.ordinal))
        );
        assert!(
            notice
                .spec
                .resources
                .last()
                .unwrap()
                .join("resource/tasks/game-resources.json")
                .is_file()
        );
        self.readiness.fetch_add(1, Ordering::SeqCst);
        if self.reject_readiness {
            return Err("durable readiness write failed".into());
        }
        Ok(())
    }
}
struct Ready {
    calls: AtomicUsize,
    recognize: bool,
    uncertain: bool,
}
impl Ready {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            recognize: true,
            uncertain: false,
        }
    }
}
impl ReadinessRunner for Ready {
    fn run(
        &self,
        n: &ReadinessNotice,
        cancel: &Cancellation,
        before_admit: &mut dyn FnMut() -> Result<()>,
    ) -> Result<ReadinessExit> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert!(!cancel.is_cancelled());
        if let Err(error) = before_admit() {
            return Ok(ReadinessExit {
                report: None,
                recovery_required: false,
                reason: Some(error.to_string()),
            });
        }
        let mut file = fs::File::create(&n.spec.callbacks)?;
        let mut events = vec![
            json!({"message":10001,"received_at_ms":1,"payload":{"taskid":1,"taskchain":"Custom"}}),
        ];
        let first = if self.recognize {
            "Planner@GameResources@Check"
        } else {
            "Unrelated@Check"
        };
        events.push(json!({"message":20002,"received_at_ms":2,"payload":{
            "taskid":1,"taskchain":"Custom","subtask":"ProcessTask",
            "first":[first],"pre_task":"Planner@GameResources@Check",
            "details":{"task":"Ready"}
        }}));
        events.push(
            json!({"message":10002,"received_at_ms":3,"payload":{"taskid":1,"taskchain":"Custom"}}),
        );
        for event in &events {
            writeln!(file, "{}", serde_json::to_string(event)?)?;
        }
        file.sync_all()?;
        Ok(ReadinessExit {
            report: Some(RunReport {
                attempt_id: n.spec.attempt_id.clone(),
                outcome: TransportOutcome::ChainsCompleted,
                task_ids: vec![1, 2],
                callbacks: n.spec.callbacks.clone(),
                callback_count: events.len() as u64,
                enhanced_screenshot: true,
            }),
            recovery_required: self.uncertain,
            reason: None,
        })
    }
}
fn adapters<'a>(
    http: &'a HttpFixture,
    ready: &'a Ready,
    clock: &'a dyn Fn() -> i64,
) -> Adapters<'a> {
    Adapters {
        client: http,
        archives: http,
        probe: &Probe,
        exporter: &planner_assets::NativeExporter,
        readiness: ready,
        now: clock,
    }
}

#[cfg(windows)]
#[test]
fn game_resources_launches_the_resolved_official_component_and_preserves_failure() {
    for (launcher, launch_result, expected_reason) in [
        (
            "priority=0 isDefault=false\r\ncom.hypergryph.arknights/com.u8.sdk.U8UnityContext\r\n",
            "Status: ok",
            None,
        ),
        (
            "No activity found",
            "Status: ok",
            Some("Android did not resolve an official game launcher component"),
        ),
        (
            "other.package/.Launcher",
            "Status: ok",
            Some("Android did not resolve an official game launcher component"),
        ),
        (
            "com.hypergryph.arknights/com.u8.sdk.U8UnityContext",
            "Status: timeout",
            Some("Android did not confirm official game launch"),
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut mumu = mumu(&root.path().join("mumu"), true);
        mumu.runner.installed.store(true, Ordering::Release);
        mumu.runner.launcher = launcher;
        mumu.runner.launch_result = launch_result;
        let outcome = execute_with(
            &Request::GameResources {
                profile: "a".into(),
                target: ApkInfo {
                    package: "com.hypergryph.arknights".into(),
                    version_code: 200,
                    version_name: "2.7.91".into(),
                },
                instance_index: 0,
            },
            &configured(root.path()),
            &context(root.path()),
            &Cancellation::new(),
            &Fence::new(),
            Some(&mumu),
            &adapters(&HttpFixture::new(), &Ready::new(), &|| 1000),
        )
        .unwrap();
        let Response::GameResources(report) = outcome.response else {
            panic!()
        };
        match (report.resources, expected_reason) {
            (ResourceStatus::Ready { .. }, None) => {}
            (ResourceStatus::Pending { reason }, Some(expected)) => {
                assert_eq!(reason.as_deref(), Some(expected));
            }
            (observed, expected) => panic!("readiness {observed:?} differed from {expected:?}"),
        }
    }
}
fn manifest(info: &planner_runtime::apk::ApkInfo) -> Vec<u8> {
    fn u16v(out: &mut Vec<u8>, v: u16) {
        out.extend(v.to_le_bytes());
    }
    fn u32v(out: &mut Vec<u8>, v: u32) {
        out.extend(v.to_le_bytes());
    }
    let strings = [
        "manifest",
        "package",
        "versionCode",
        "versionName",
        &info.package,
        &info.version_name,
    ];
    let mut content = Vec::new();
    let mut offsets = Vec::new();
    for s in strings {
        assert!(s.len() < 128);
        offsets.push(content.len() as u32);
        content.extend([s.len() as u8, s.len() as u8]);
        content.extend(s.as_bytes());
        content.push(0);
    }
    let mut pool = Vec::new();
    u16v(&mut pool, 1);
    u16v(&mut pool, 28);
    u32v(&mut pool, (28 + 4 * strings.len() + content.len()) as u32);
    u32v(&mut pool, strings.len() as u32);
    u32v(&mut pool, 0);
    u32v(&mut pool, 0x100);
    u32v(&mut pool, (28 + 4 * strings.len()) as u32);
    u32v(&mut pool, 0);
    for offset in offsets {
        u32v(&mut pool, offset);
    }
    pool.extend(content);
    let mut node = Vec::new();
    u16v(&mut node, 0x102);
    u16v(&mut node, 16);
    u32v(&mut node, 96);
    u32v(&mut node, 1);
    u32v(&mut node, u32::MAX);
    u32v(&mut node, u32::MAX);
    u32v(&mut node, 0);
    for v in [20, 20, 3, 0, 0, 0] {
        u16v(&mut node, v);
    }
    for (key, raw, kind, value) in [
        (1, 4, 3, 4),
        (2, u32::MAX, 0x10, info.version_code as u32),
        (3, 5, 3, 5),
    ] {
        u32v(&mut node, u32::MAX);
        u32v(&mut node, key);
        u32v(&mut node, raw);
        u16v(&mut node, 8);
        node.extend([0, kind]);
        u32v(&mut node, value);
    }
    let mut out = Vec::new();
    u16v(&mut out, 3);
    u16v(&mut out, 8);
    u32v(&mut out, (8 + pool.len() + node.len()) as u32);
    out.extend(pool);
    out.extend(node);
    out
}
fn apk_bytes() -> Vec<u8> {
    let metadata = ApkInfo {
        package: planner_runtime::game_update::PACKAGE.into(),
        version_code: 200,
        version_name: "2.7.91".into(),
    };
    zipped(&[
        ("AndroidManifest.xml", &manifest(&metadata)),
        ("padding.bin", &vec![0; 256 * 1024]),
    ])
}
#[test]
fn runtime_prepare_checks_actual_core_and_returns_all_immutable_pins() {
    let root = tempfile::tempdir().unwrap();
    let config = configured(root.path());
    let context = context(root.path());
    let h = HttpFixture::new();
    let r = Ready::new();
    let a = adapters(&h, &r, &|| 1000);
    let cancel = Cancellation::new();
    let fence = Fence::new();
    let result = execute_with::<Adb, Sessions>(
        &Request::RuntimePrepare,
        &config,
        &context,
        &cancel,
        &fence,
        None,
        &a,
    )
    .unwrap();
    assert_eq!(result.pins.len(), 3);
    let Response::Runtime(report) = result.response else {
        panic!()
    };
    assert_eq!(report.core_version, "6.22.0");
    assert_eq!(report.resources.len(), 3);
    assert_eq!(
        fs::read(report.resources[1].join("resource/retained.png")).unwrap(),
        b"old incremental asset"
    );
    assert_eq!(
        fs::read(report.resources[1].join("resource/new.png")).unwrap(),
        b"delta"
    );
    assert!(
        report.resources[2]
            .join("gui/StageActivityV2.json")
            .is_file()
    );
    assert!(
        fs::read_to_string(report.resources[0].join("resource/version.json"))
            .unwrap()
            .contains("11-13")
    );
    assert_eq!(fence.installs.load(Ordering::SeqCst), 0);
}
#[test]
fn runtime_prepare_patched_mode_returns_patched_core_and_official_base_pins() {
    let root = tempfile::tempdir().unwrap();
    let mut config = configured(root.path());
    config.config.maa_core.core_mode = planner_core::config::CoreMode::Patched;
    let context = context(root.path());
    let h = HttpFixture::new();
    let r = Ready::new();
    let a = adapters(&h, &r, &|| 1000);
    let cancel = Cancellation::new();
    let fence = Fence::new();
    let result = execute_with::<Adb, Sessions>(
        &Request::RuntimePrepare,
        &config,
        &context,
        &cancel,
        &fence,
        None,
        &a,
    )
    .unwrap();
    assert_eq!(result.pins.len(), 4);
    let Response::Runtime(report) = result.response else {
        panic!()
    };
    assert_eq!(report.core_version, "6.22.0+patches.9");
    assert_eq!(report.resources.len(), 3);
    assert!(
        fs::read_to_string(report.resources[0].join("resource/version.json"))
            .unwrap()
            .contains("11-13")
    );
}
#[test]
fn explicit_resource_check_preserves_override_and_update_publishes_copied_merge() {
    let root = tempfile::tempdir().unwrap();
    let mut config = configured(root.path());
    let base = root.path().join("provided-resource");
    fs::create_dir(&base).unwrap();
    fs::write(
        base.join("version.json"),
        br#"{"last_updated":"2026-11-13 00:00:00.000"}"#,
    )
    .unwrap();
    fs::write(base.join("retained.png"), b"user resource").unwrap();
    config.config.maa_core.resource_dir = Some(base.clone());
    let context = context(root.path());
    let h = HttpFixture::new();
    let r = Ready::new();
    let a = adapters(&h, &r, &|| 1000);
    let c = Cancellation::new();
    let fence = Fence::new();
    let checked = execute_with::<Adb, Sessions>(
        &Request::ResourcePrepareAndCheck,
        &config,
        &context,
        &c,
        &fence,
        None,
        &a,
    )
    .unwrap();
    let Response::Resource(report) = checked.response else {
        panic!()
    };
    assert!(report.available);
    assert!(checked.pins.is_empty());
    assert_eq!(h.calls.lock().unwrap().as_slice(), [VERSION]);
    let updated = execute_with::<Adb, Sessions>(
        &Request::ResourceUpdate,
        &config,
        &context,
        &c,
        &fence,
        None,
        &a,
    )
    .unwrap();
    assert_eq!(updated.pins.len(), 1);
    let Response::Resource(report) = updated.response else {
        panic!()
    };
    assert!(!report.available);
    assert_ne!(report.directory, base);
    assert_eq!(
        fs::read(report.directory.join("retained.png")).unwrap(),
        b"user resource"
    );
    assert!(
        fs::read_to_string(base.join("version.json"))
            .unwrap()
            .contains("11-13")
    );
}
#[test]
fn explicit_activity_fetch_freezes_hot_documents_and_single_commit_game_tables() {
    let root = tempfile::tempdir().unwrap();
    let config = configured(root.path());
    let context = context(root.path());
    let h = HttpFixture::new();
    let r = Ready::new();
    let a = adapters(&h, &r, &|| 1000);
    let result = execute_with::<Adb, Sessions>(
        &Request::ActivityFetch,
        &config,
        &context,
        &Cancellation::new(),
        &Fence::new(),
        None,
        &a,
    )
    .unwrap();
    let Response::Activity(report) = result.response else {
        panic!()
    };
    assert_eq!(report.catalog_commit, "a".repeat(40));
    assert!(report.data.side_stories.is_empty());
    assert!(report.regions.is_empty());
    assert_eq!(result.pins.len(), 1);
    assert_eq!(
        h.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|url| url.contains("/gamedata/excel/"))
            .count(),
        6
    );
    assert!(!h.calls.lock().unwrap().iter().any(|u| u.contains("/news")));
}
#[test]
fn news_is_explicit_and_cache_cleanup_keeps_unknown_and_protected_files() {
    let root = tempfile::tempdir().unwrap();
    let config = configured(root.path());
    let mut context = context(root.path());
    let h = HttpFixture::new();
    h.put(
        "https://ak.hypergryph.com/api/news?page=1",
        json!({"code":0,"data":{"list":[],"end":true}}),
    );
    let r = Ready::new();
    let a = adapters(&h, &r, &|| 2_000_000_000);
    let c = Cancellation::new();
    let fence = Fence::new();
    let result = execute_with::<Adb, Sessions>(
        &Request::NewsCollect {
            budget: planner_runtime::news::Budget {
                max_pages: 1,
                max_articles: 1,
                failure_backoff: 30,
            },
        },
        &config,
        &context,
        &c,
        &fence,
        None,
        &a,
    )
    .unwrap();
    let Response::News(report) = result.response else {
        panic!()
    };
    assert!(report.index.is_file());
    let downloads = context.cache_directory.join("downloads");
    fs::create_dir_all(&downloads).unwrap();
    let protected = downloads.join("a".repeat(64));
    let removable = downloads.join("b".repeat(64));
    fs::write(&protected, b"protected").unwrap();
    fs::write(&removable, b"rebuildable").unwrap();
    fs::write(downloads.join("user.txt"), b"unknown").unwrap();
    context.protection_paths.push(protected.clone());
    fs::create_dir_all(config.config.maa_core.directory.join("snapshots")).unwrap();
    let result = execute_with::<Adb, Sessions>(
        &Request::CacheClean,
        &config,
        &context,
        &c,
        &fence,
        None,
        &a,
    )
    .unwrap();
    let Response::Cache(report) = result.response else {
        panic!()
    };
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(protected.exists());
    assert!(!removable.exists());
    assert!(downloads.join("user.txt").exists());
    assert!(
        context
            .cache_directory
            .join("official-news/index.json")
            .exists()
    );
}
#[test]
fn maintenance_clock_uses_configured_shanghai_time() {
    use chrono::TimeZone;
    let at = |h, m| {
        chrono_tz::Asia::Shanghai
            .with_ymd_and_hms(2026, 11, 14, h, m, 0)
            .unwrap()
            .timestamp()
    };
    let config = planner_core::config::GameUpdate::default();
    assert_eq!(
        next_update_at(&config, at(10, 59), false).unwrap(),
        at(11, 0)
    );
    assert_eq!(next_update_at(&config, at(11, 0), true).unwrap(), at(11, 0));
    assert_eq!(
        next_update_at(&config, at(11, 0), false).unwrap(),
        at(11, 0) + 86400
    );
}
#[cfg(windows)]
#[test]
fn install_requires_durable_barrier_and_success_stays_pending_until_yellow_start() {
    for (reject_install, reject_readiness, recognize, uncertain) in [
        (true, false, true, false),
        (false, true, true, false),
        (false, false, false, false),
        (false, false, true, true),
        (false, false, true, false),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = configured(root.path());
        let context = context(root.path());
        let mumu = mumu(&root.path().join("mumu"), true);
        let h = HttpFixture::new();
        let mut r = Ready::new();
        r.recognize = recognize;
        r.uncertain = uncertain;
        let a = adapters(&h, &r, &|| 1000);
        let mut fence = Fence::new();
        fence.reject_install = reject_install;
        fence.reject_readiness = reject_readiness;
        let result = execute_with(
            &Request::GameUpdate,
            &config,
            &context,
            &Cancellation::new(),
            &fence,
            Some(&mumu),
            &a,
        )
        .unwrap();
        let Response::Game(report) = result.response else {
            panic!()
        };
        assert_eq!(fence.installs.load(Ordering::SeqCst), 1);
        assert!(
            matches!(report.units[0].resources, ResourceStatus::Pending { .. }) == !reject_install
        );
        assert_eq!(fence.readiness.load(Ordering::SeqCst), 0);
        assert!(
            !mumu
                .runner
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|args| args.iter().any(|s| s == "start"))
        );
        if !reject_install {
            let result = execute_with(
                &Request::GameResources {
                    profile: "a".into(),
                    target: report.latest.metadata,
                    instance_index: 0,
                },
                &config,
                &context,
                &Cancellation::new(),
                &fence,
                Some(&mumu),
                &a,
            )
            .unwrap();
            let Response::GameResources(report) = result.response else {
                panic!()
            };
            assert_eq!(report.profile, "a");
            assert_eq!(
                matches!(report.resources, ResourceStatus::Ready { .. }),
                !reject_readiness && recognize && !uncertain
            );
            assert_eq!(report.recovery_required, uncertain);
        }
        let calls = mumu.runner.calls.lock().unwrap();
        let installed = calls.iter().any(|v| v.iter().any(|s| s == "install"));
        assert_eq!(installed, !reject_install);
        let launched = calls.iter().any(|v| v.iter().any(|s| s == "start"));
        assert_eq!(launched, !reject_install && !reject_readiness);
        assert!(calls.iter().all(|args| {
            !args
                .iter()
                .any(|v| matches!(v.as_str(), "launch" | "shutdown" | "exit"))
        }));
    }
}
#[cfg(windows)]
#[test]
fn inspect_and_closed_emulators_never_install_or_start_game() {
    for running in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let config = configured(root.path());
        let context = context(root.path());
        let mumu = mumu(&root.path().join("mumu"), running);
        let h = HttpFixture::new();
        let r = Ready::new();
        let a = adapters(&h, &r, &|| 1000);
        let fence = Fence::new();
        let result = execute_with(
            &Request::GameInspect {
                profiles: vec!["a".into()],
            },
            &config,
            &context,
            &Cancellation::new(),
            &fence,
            Some(&mumu),
            &a,
        )
        .unwrap();
        let Response::Game(report) = result.response else {
            panic!()
        };
        assert!(matches!(
            report.units[0].resources,
            ResourceStatus::NotRequested
        ));
        assert_eq!(fence.installs.load(Ordering::SeqCst), 0);
        assert!(
            mumu.runner
                .calls
                .lock()
                .unwrap()
                .iter()
                .all(|a| !a.iter().any(|s| matches!(
                    s.as_str(),
                    "install" | "start" | "force-stop" | "launch" | "shutdown"
                )))
        );
    }
}

#[cfg(windows)]
#[test]
fn readiness_native_worker_waits_for_cancelled_process_exit_without_game_or_service() {
    use std::{
        process::Command,
        time::{Duration, Instant},
    };
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("worker.c");
    let executable = root.path().join("worker.exe");
    fs::write(
        &source,
        include_str!("../../planner-runtime/tests/fixtures/protocol_worker.c"),
    )
    .unwrap();
    let compiled = Command::new("cl.exe")
        .arg("/nologo")
        .arg(&source)
        .arg(format!("/Fe:{}", executable.display()))
        .arg(format!("/Fo:{}", root.path().join("worker.obj").display()))
        .status()
        .unwrap();
    assert!(compiled.success());
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    let spec = planner_runtime::core::RunSpec {
        attempt_id: "fixture".into(),
        library: root.path().join("lib/MaaCore.dll"),
        expected_core_version: "6.22.0".into(),
        resources: vec![root.path().join("resources")],
        work_dir: work.clone(),
        callbacks: work.join("callbacks.jsonl"),
        transport: planner_runtime::device::CoreTransport::mumu12(root.path().join("mumu"), 0),
        adb: root.path().join("adb.exe"),
        address: "127.0.0.1:16384".into(),
        touch_mode: "MiniTouch".into(),
        client_type: "Official".into(),
        tasks: vec![planner_runtime::core::Task {
            name: "Custom".into(),
            params: json!({}),
        }],
        core: Default::default(),
        ocr: None,
        instance_options: BTreeMap::new(),
        execution_timeout_seconds: 60,
    };
    let notice = ReadinessNotice {
        operation_id: "fixture-op".into(),
        ordinal: 0,
        profile: "a".into(),
        target: ApkInfo {
            package: "com.hypergryph.arknights".into(),
            version_code: 200,
            version_name: "2.7.91".into(),
        },
        spec,
        dependencies: vec![],
        worker_root: root.path().join("worker"),
    };
    let runner = NativeReadiness { executable };
    let cancel = Cancellation::new();
    let mut admitted = 0;
    let start = Instant::now();
    let exit = runner
        .run(&notice, &cancel, &mut || {
            admitted += 1;
            cancel.cancel();
            Ok(())
        })
        .unwrap();
    assert!(!exit.recovery_required);
    assert!(matches!(
        exit.report.unwrap().outcome,
        TransportOutcome::Cancelled
    ));
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(admitted, 1);
}

#[test]
fn readiness_graph_uses_yellow_start_and_never_logs_in() {
    let nodes = readiness_nodes(30).unwrap();
    let ready = &nodes["Planner@GameResources@Ready"];
    assert_eq!(ready["template"], "GameStart.png");
    assert_eq!(ready["action"], "DoNothing");
    assert_eq!(nodes["Planner@GameResources@Wait"]["postDelay"], 30000);
    assert!(nodes.get("Planner@GameResources@Check").is_some());
    assert!(readiness_nodes(1).is_err());
}

#[cfg(windows)]
#[test]
fn uncertain_apk_install_requires_recovery_and_never_runs_resource_readiness() {
    let root = tempfile::tempdir().unwrap();
    let config = configured(root.path());
    let context = context(root.path());
    let mut mumu = mumu(&root.path().join("mumu"), true);
    mumu.runner.uncertain_install = true;
    let h = HttpFixture::new();
    let r = Ready::new();
    let a = adapters(&h, &r, &|| 1000);
    let fence = Fence::new();
    let outcome = execute_with(
        &Request::GameUpdate,
        &config,
        &context,
        &Cancellation::new(),
        &fence,
        Some(&mumu),
        &a,
    )
    .unwrap();
    assert!(!outcome.succeeded());
    let Response::Game(report) = outcome.response else {
        panic!()
    };
    assert!(report.recovery_required);
    assert!(matches!(
        report.units[0].apk.status,
        planner_runtime::game_update::UnitStatus::RecoveryRequired
    ));
    assert!(matches!(
        report.units[0].resources,
        ResourceStatus::Pending { .. }
    ));
    assert!(
        !mumu
            .runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|args| args.iter().any(|s| s == "start"))
    );
}

#[test]
fn daily_public_check_reobserves_versions_and_reuses_verified_catalog() {
    use planner_daemon::production::public::Preparation;
    let root = tempfile::tempdir().unwrap();
    let config = configured(root.path());
    let http = HttpFixture::new();
    let shared = Preparation::default();
    let run = |cancel: &Cancellation| {
        shared.check(
            &config,
            &http,
            &planner_assets::NativeExporter,
            &http,
            &Probe,
            cancel,
            &|| 2000,
            &|_, _| {},
        )
    };
    let first = run(&Cancellation::new()).unwrap();
    let second = run(&Cancellation::new()).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&first, &second));
    assert!(std::sync::Arc::ptr_eq(
        first.inputs.catalog.as_ref().unwrap(),
        second.inputs.catalog.as_ref().unwrap()
    ));
    let calls = http.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|url| url.as_str() == planner_runtime::snapshots::RELEASE_URL)
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|url| url.ends_with("/git/ref/heads/master"))
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|url| url.ends_with("/zone_table.json"))
            .count(),
        1
    );
    drop(calls);
    let cancelled = Cancellation::new();
    cancelled.cancel();
    assert!(run(&cancelled).is_err());
}
