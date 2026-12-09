#![cfg(windows)]
mod support;
use planner_core::{
    config::Snapshot,
    state::{Request as StoredRequest, Store},
};
use planner_daemon::{
    Endpoint, Options, Result, client,
    runtime::{Binding, Dependency, Execution, ManagedWorker, Prepared, Runtime},
    transport,
};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    core::{RunReport, RunSpec, TransportOutcome},
    snapshots::{Kind, SnapshotStore},
    worker::Event,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
static LOCK: Mutex<()> = Mutex::new(());
fn wait_endpoint(state: &Path) -> Endpoint {
    let start = Instant::now();
    loop {
        if let Ok(endpoint) = transport::endpoint(&state.join("control.json"))
            && client::request(&endpoint, "daemon.status", json!({}))
                .ok()
                .is_some_and(|v| v["ok"] == true)
        {
            return endpoint;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "daemon readiness timeout"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn rpc(endpoint: &Endpoint, method: &str, params: Value) -> Value {
    client::request(endpoint, method, params).unwrap()
}
fn until(
    endpoint: &Endpoint,
    method: &str,
    params: Value,
    check: impl Fn(&Value) -> bool,
) -> Value {
    let start = Instant::now();
    loop {
        let result = rpc(endpoint, method, params.clone());
        if check(&result) {
            return result;
        }
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "condition timeout: {result}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn config(enabled: bool) -> String {
    documents(enabled, "").encode().unwrap()
}
fn replace_params(enabled: bool, label: &str) -> Value {
    let docs = documents(enabled, label);
    json!({"toml": docs.daemon, "profiles": docs.accounts})
}
fn documents(enabled: bool, label: &str) -> planner_core::config::workspace::Documents {
    planner_core::config::workspace::Documents {
        daemon: format!(
            "{}\n# {label}\n",
            planner_core::config::workspace::DEFAULT_CONFIG
        ),
        accounts: [(
            "fixture".into(),
            format!("name='fixture'\nenabled={enabled}\n"),
        )]
        .into(),
    }
}
struct ChildGuard(std::process::Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[test]
fn real_daemon_auth_configuration_concurrency_reload_restart_and_exit() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    fs::write(&path, "invalid TOML =\n").unwrap();
    let state = root.path().join("daemon");
    let binary = Path::new(env!("CARGO_BIN_EXE_planner-daemon"));
    let child = Command::new(binary)
        .arg("run")
        .arg("--config")
        .arg(&path)
        .arg("--state-dir")
        .arg(&state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut child = ChildGuard(child);
    let endpoint = wait_endpoint(&state);
    assert_eq!(
        rpc(&endpoint, "daemon.status", json!({}))["result"]["config_valid"],
        false
    );
    assert_eq!(
        rpc(&endpoint, "config.replace", replace_params(false, ""))["ok"],
        true
    );
    let account_path = root.path().join("profiles/fixture.toml");
    let original_root = fs::read(&path).unwrap();
    let original_account = fs::read(&account_path).unwrap();
    let mut empty = documents(false, "");
    empty.accounts.clear();
    let archive = empty.encode().unwrap();
    for method in ["config.validate", "config.replace"] {
        for params in [
            json!({"toml":archive}),
            json!({"toml":archive,"profiles":{}}),
        ] {
            let result = rpc(&endpoint, method, params);
            assert_eq!(
                result["error"]["code"], "invalid_config",
                "{method}: {result}"
            );
            assert_eq!(fs::read(&path).unwrap(), original_root);
            assert_eq!(fs::read(&account_path).unwrap(), original_account);
        }
    }
    let escaped = state
        .join("control.json")
        .to_string_lossy()
        .replace('\'', "''");
    let script = format!(
        "$a=Get-Acl -LiteralPath '{escaped}'; @{{protected=$a.AreAccessRulesProtected; identities=@($a.GetAccessRules($true,$true,[System.Security.Principal.SecurityIdentifier]) | ForEach-Object {{$_.IdentityReference.Value}})}} | ConvertTo-Json -Compress"
    );
    let output = Command::new("powershell.exe")
        .arg("-NonInteractive")
        .arg("-Command")
        .arg(script)
        .output()
        .unwrap();
    assert!(output.status.success());
    let acl: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(acl["protected"], true);
    let identities = acl["identities"].as_array().unwrap();
    assert_eq!(identities.len(), 3);
    assert!(identities.contains(&json!("S-1-5-18")));
    assert!(identities.contains(&json!("S-1-5-32-544")));
    let response = reqwest::blocking::Client::new()
        .post(format!("http://{}/rpc", endpoint.address))
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .unwrap();
    assert_eq!(response.status(), 401);
    assert!(!response.text().unwrap().contains(&endpoint.token));
    let status = rpc(&endpoint, "daemon.status", json!({}));
    assert_eq!(status["result"]["config_valid"], true);
    assert!(
        status["result"]["operations"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        !serde_json::to_string(&status)
            .unwrap()
            .contains(&endpoint.token)
    );
    assert_eq!(
        rpc(&endpoint, "not.available", json!({}))["error"]["code"],
        "not_found"
    );
    assert_eq!(
        rpc(&endpoint, "daemon.status", json!({"unknown":1}))["error"]["code"],
        "invalid_request"
    );
    let source = rpc(&endpoint, "config.get", json!({}));
    let revision = source["result"]["revision"].as_str().unwrap().to_owned();
    let workers: Vec<_> = (0..2)
        .map(|i| {
            let endpoint = endpoint.clone();
            let revision = revision.clone();
            std::thread::spawn(move || {
                let mut params = replace_params(false, &i.to_string());
                params["expected_revision"] = revision.into();
                rpc(&endpoint, "config.replace", params)
            })
        })
        .collect();
    assert_eq!(
        workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .filter(|v| v["ok"] == true)
            .count(),
        1
    );
    let active = rpc(&endpoint, "config.get", json!({}));
    let invalid = "cleanup=false\n";
    fs::write(&path, invalid).unwrap();
    assert_eq!(
        rpc(&endpoint, "config.reload", json!({}))["error"]["code"],
        "invalid_config"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    let after = rpc(&endpoint, "config.get", json!({}));
    assert_eq!(after["result"]["revision"], active["result"]["revision"]);
    assert_ne!(
        after["result"]["observed_revision"],
        active["result"]["revision"]
    );
    assert_eq!(after["result"]["valid"], true);
    assert_eq!(rpc(&endpoint, "profile.list", json!({}))["ok"], true);
    assert_eq!(
        rpc(&endpoint, "config.replace", replace_params(false, ""))["ok"],
        true
    );
    // A client disappearing after a query cannot own daemon lifetime.
    let socket = TcpStream::connect(endpoint.address).unwrap();
    drop(socket);
    assert_eq!(rpc(&endpoint, "daemon.status", json!({}))["ok"], true);
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let proxied = Command::new(binary)
        .arg("ctl")
        .arg("--state-dir")
        .arg(&state)
        .arg("daemon.status")
        .env("HTTP_PROXY", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("http_proxy", &proxy_url)
        .env("all_proxy", &proxy_url)
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .output()
        .unwrap();
    assert!(proxied.status.success());
    assert!(matches!(proxy.accept(),Err(error)if error.kind()==std::io::ErrorKind::WouldBlock));
    let mut duplicate = Command::new(binary)
        .arg("run")
        .arg("--config")
        .arg(&path)
        .arg("--state-dir")
        .arg(root.path().join("other-state"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert!(!duplicate.wait().unwrap().success());
    let result = Command::new(binary)
        .arg("ctl")
        .arg("--state-dir")
        .arg(&state)
        .arg("daemon.restart")
        .arg("--timeout")
        .arg("20")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let new = wait_endpoint(&state);
    assert_ne!(endpoint.generation, new.generation);
    assert_ne!(endpoint.token, new.token);
    assert_eq!(child.0.wait().unwrap().code(), Some(75));
    let result = Command::new(binary)
        .arg("ctl")
        .arg("--state-dir")
        .arg(&state)
        .arg("daemon.stop")
        .arg("--timeout")
        .arg("20")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "ctl stop failed: {} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!state.join("control.json").exists());
    let result = Command::new(binary)
        .arg("ctl")
        .arg("--state-dir")
        .arg(&state)
        .arg("daemon.status")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!state.join("control.json").exists());
}
struct Fixture {
    startup: Option<(Arc<AtomicBool>, std::sync::mpsc::SyncSender<()>)>,
    account_calls: AtomicUsize,
    gate: AtomicBool,
    hold_cancelled: AtomicBool,
    auto_complete: AtomicBool,
    starts: AtomicUsize,
    admitted: Arc<AtomicUsize>,
    snapshot_root: PathBuf,
    source: PathBuf,
}
impl Runtime for Fixture {
    fn emulator_startup(&self, _: &Snapshot) -> Option<planner_daemon::runtime::EmulatorStartup> {
        let (release, draining) = self.startup.clone()?;
        Some(Box::new(move |cancel| {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !cancel.is_cancelled() {
                if Instant::now() >= deadline {
                    return Err("startup cancellation timed out".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            draining.send(())?;
            while !release.load(Ordering::Acquire) {
                if Instant::now() >= deadline {
                    return Err("startup fixture timed out".into());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }))
    }
    fn account_available(&self) -> bool {
        true
    }
    fn account(
        &self,
        _: &Snapshot,
        profile: &str,
        now: i64,
        cancel: &Cancellation,
    ) -> Result<Value> {
        self.account_calls.fetch_add(1, Ordering::SeqCst);
        while self.gate.load(Ordering::SeqCst) {
            if cancel.is_cancelled() {
                return Err("fixture account cancelled".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(json!({"profile":profile,"fetched_at":now,"store_ts":now,"inventory":{"fixture":1}}))
    }
    fn prepare(
        &self,
        id: &str,
        execution: &Execution,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
    ) -> Result<Prepared> {
        while self.gate.load(Ordering::Acquire) {
            if cancel.is_cancelled() && !self.hold_cancelled.load(Ordering::Acquire) {
                return Err("preparation cancelled".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let store = SnapshotStore::new(&self.snapshot_root)?;
        let pin = store.publish_tree(&self.source, Kind::Resource, None)?;
        let spec = RunSpec {
            attempt_id: id.into(),
            library: root.join("fake.dll"),
            expected_core_version: "fixture".into(),
            resources: vec![pin.snapshot.directory.clone()],
            work_dir: root.join("work"),
            callbacks: root.join("work/callbacks.jsonl"),
            transport: planner_runtime::device::CoreTransport::mumu12(
                self.source.parent().unwrap().join("mumu"),
                1,
            ),
            adb: root.join("adb.exe"),
            address: "127.0.0.1:1".into(),
            touch_mode: "MiniTouch".into(),
            client_type: "Official".into(),
            tasks: execution.tasks.clone(),
            core: Default::default(),
            ocr: None,
            instance_options: BTreeMap::new(),
            execution_timeout_seconds: 20,
        };
        let binding = Binding {
            activity_lifetimes: vec![],
            asset_dependencies: Vec::new(),
            executor_request: None,
            business_manifest: Vec::new(),
            activity_scope: Vec::new(),
            diagnostics: Vec::new(),
            profile: execution.profile.clone(),
            emulator_name: config
                .config
                .profiles
                .iter()
                .find(|p| p.name == execution.profile)
                .unwrap()
                .emulator_name()
                .into(),
            dependencies: vec![Dependency {
                root: self.snapshot_root.clone(),
                id: pin.snapshot.id.clone(),
            }],
            spec: Some(spec),
        };
        Ok(Prepared {
            asset_pins: Vec::new(),
            initial_report: None,
            binding,
            pins: vec![pin.into()],
        })
    }
    fn start(&self, prepared: &Prepared, _root: &Path) -> Result<Box<dyn ManagedWorker>> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(FakeWorker {
            spec: prepared.spec()?.clone(),
            ready: false,
            admitted: false,
            cancelled: false,
            done: false,
            auto_complete: self.auto_complete.load(Ordering::Acquire),
            admit_count: self.admitted.clone(),
        }))
    }
    fn emulators(&self, _: &Snapshot) -> Result<Value> {
        Ok(json!([{"index":1,"name":"fixture","running":true}]))
    }
}
struct FakeWorker {
    spec: RunSpec,
    ready: bool,
    admitted: bool,
    cancelled: bool,
    done: bool,
    auto_complete: bool,
    admit_count: Arc<AtomicUsize>,
}
impl ManagedWorker for FakeWorker {
    fn poll(&mut self) -> Result<Vec<Event>> {
        if !self.ready {
            self.ready = true;
            return Ok(vec![Event::Ready]);
        }
        if self.admitted && (self.cancelled || self.auto_complete) {
            self.done = true;
            fs::create_dir_all(&self.spec.work_dir)?;
            fs::write(&self.spec.callbacks, "{\"message\":10004,\"payload\":{}}\n")?;
            return Ok(vec![]);
        }
        Ok(vec![])
    }
    fn admit(&mut self, allowed: bool) -> Result<()> {
        self.admitted = allowed;
        if allowed {
            self.admit_count.fetch_add(1, Ordering::SeqCst);
        } else {
            self.done = true;
        }
        Ok(())
    }
    fn cancel(&mut self) -> Result<()> {
        self.cancelled = true;
        Ok(())
    }
    fn try_exit(&mut self) -> Result<Option<bool>> {
        Ok(self.done.then_some(true))
    }
    fn report(&self) -> Option<RunReport> {
        self.done.then(|| RunReport {
            attempt_id: self.spec.attempt_id.clone(),
            outcome: if self.cancelled {
                TransportOutcome::Cancelled
            } else {
                TransportOutcome::ChainsCompleted
            },
            task_ids: vec![1],
            callbacks: self.spec.callbacks.clone(),
            callback_count: 1,
            enhanced_screenshot: true,
        })
    }
    fn failure(&self) -> bool {
        false
    }
    fn terminate(&mut self) -> Result<()> {
        self.done = true;
        Ok(())
    }
}
fn fixture(root: &Path) -> Arc<Fixture> {
    let source = root.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("version.json"), b"{}").unwrap();
    Arc::new(Fixture {
        startup: None,
        account_calls: AtomicUsize::new(0),
        gate: AtomicBool::new(true),
        hold_cancelled: AtomicBool::new(false),
        auto_complete: AtomicBool::new(false),
        starts: AtomicUsize::new(0),
        admitted: Arc::new(AtomicUsize::new(0)),
        snapshot_root: root.join("snapshots"),
        source,
    })
}
#[test]
fn stalled_emulator_startup_serves_status_and_drains_before_exit() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(true), None).unwrap();
    let state = root.path().join("daemon");
    let release = Arc::new(AtomicBool::new(false));
    let mut runtime = fixture(root.path());
    let (draining, cancelled) = std::sync::mpsc::sync_channel(1);
    Arc::get_mut(&mut runtime).unwrap().startup = Some((release.clone(), draining));
    let options = Options {
        config: path,
        state_dir: state.clone(),
        web_port: None,
        web_address: None,
    };
    let server = std::thread::spawn(move || transport::run(options, Some(runtime)).unwrap());
    let endpoint = wait_endpoint(&state);
    assert_eq!(
        rpc(&endpoint, "daemon.status", json!({}))["result"]["emulator_startup_pending"],
        true
    );
    assert_eq!(
        rpc(&endpoint, "execution.run", json!({}))["error"]["code"],
        "busy"
    );
    assert_eq!(
        rpc(&endpoint, "daemon.stop", json!({}))["result"]["accepted"],
        true
    );
    assert_eq!(
        rpc(&endpoint, "daemon.status", json!({}))["result"]["draining"],
        true
    );
    cancelled.recv_timeout(Duration::from_secs(5)).unwrap();
    release.store(true, Ordering::Release);
    assert_eq!(server.join().unwrap(), 0);
    assert!(!state.join("control.json").exists());
}

#[test]
fn fixture_actor_keeps_queries_responsive_admits_once_cancels_after_exit_and_releases_pins() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(true), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    let options = Options {
        config: path,
        state_dir: state.clone(),
        web_port: None,
        web_address: None,
    };
    let cloned = runtime.clone();
    let server = std::thread::spawn(move || transport::run(options, Some(cloned)).unwrap());
    let endpoint = wait_endpoint(&state);
    let params = json!({"profile":"fixture","idempotency_key":"request","tasks":[{"name":"Award","params":{}}]});
    let body = serde_json::to_vec(
        &json!({"request_id":"disconnected-client","method":"execution.run","params":params}),
    )
    .unwrap();
    let mut disconnected = TcpStream::connect(endpoint.address).unwrap();
    write!(disconnected,"POST /rpc HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",endpoint.address,endpoint.token,body.len()).unwrap();
    disconnected.write_all(&body).unwrap();
    drop(disconnected);
    until(
        &endpoint,
        "operation.find",
        json!({"idempotency_key":"request"}),
        |value| value["ok"] == true,
    );
    let accepted = rpc(&endpoint, "execution.run", params.clone());
    assert_eq!(accepted["ok"], true);
    let id = accepted["result"]["operation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        rpc(&endpoint, "execution.run", params)["result"]["operation_id"],
        id
    );
    let busy = rpc(
        &endpoint,
        "execution.run",
        json!({"profile":"fixture","idempotency_key":"other","tasks":[{"name":"Award","params":{}}]}),
    );
    assert_eq!(busy["error"]["code"], "conflict");
    let start = Instant::now();
    assert_eq!(rpc(&endpoint, "daemon.status", json!({}))["ok"], true);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(runtime.starts.load(Ordering::SeqCst), 0);
    runtime.gate.store(false, Ordering::Release);
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "running",
    );
    assert_eq!(runtime.admitted.load(Ordering::SeqCst), 1);
    let store = SnapshotStore::new(&runtime.snapshot_root).unwrap();
    let pin = store
        .publish_tree(&runtime.source, Kind::Resource, None)
        .unwrap();
    let snapshot_id = pin.snapshot.id.clone();
    drop(pin);
    assert!(!store.remove_unpinned(&snapshot_id).unwrap());
    rpc(&endpoint, "operation.cancel", json!({"operation_id":id}));
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "cancelled",
    );
    assert!(store.remove_unpinned(&snapshot_id).unwrap());
    assert!(
        rpc(&endpoint, "event.list", json!({}))["result"]
            .as_array()
            .unwrap()
            .len()
            > 2
    );
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
}

#[test]
fn preparing_cancel_keeps_occupancy_and_idempotency_ignores_later_config_revision() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(true), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    runtime.hold_cancelled.store(true, Ordering::Release);
    let cloned = runtime.clone();
    let server = std::thread::spawn(move || {
        transport::run(
            Options {
                config: path,
                state_dir: state.clone(),
                web_port: None,
                web_address: None,
            },
            Some(cloned),
        )
        .unwrap()
    });
    let endpoint = wait_endpoint(&root.path().join("daemon"));
    let params = json!({"profile":"fixture","idempotency_key":"original","tasks":[{"name":"Award","params":{}}]});
    let ack = rpc(&endpoint, "execution.run", params.clone());
    let id = ack["result"]["operation_id"].as_str().unwrap();
    assert_eq!(
        rpc(&endpoint, "operation.get", json!({"operation_id":id}))["result"]["status"],
        "preparing"
    );
    rpc(
        &endpoint,
        "config.replace",
        replace_params(true, "changed revision"),
    );
    assert_eq!(
        rpc(&endpoint, "execution.run", params)["result"],
        ack["result"]
    );
    assert_eq!(
        rpc(
            &endpoint,
            "execution.run",
            json!({"profile":"fixture","idempotency_key":"no-depot","tasks":[{"name":"Depot","params":{}}]})
        )["error"]["code"],
        "invalid_request"
    );
    assert_eq!(
        rpc(
            &endpoint,
            "execution.run",
            json!({"profile":"fixture","idempotency_key":"original","tasks":[{"name":"Recruit","params":{}}]})
        )["error"]["code"],
        "conflict"
    );
    let cancelled = rpc(&endpoint, "operation.cancel", json!({"operation_id":id}));
    assert_eq!(cancelled["result"]["status"], "preparing");
    assert_eq!(cancelled["result"]["cancel_requested"], true);
    assert_eq!(
        rpc(
            &endpoint,
            "execution.run",
            json!({"profile":"fixture","idempotency_key":"another","tasks":[{"name":"Award","params":{}}]})
        )["error"]["code"],
        "conflict"
    );
    runtime.hold_cancelled.store(false, Ordering::Release);
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "cancelled",
    );
    assert_eq!(runtime.starts.load(Ordering::SeqCst), 0);
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
}
#[test]
fn restart_quarantines_unknown_work_rebuilds_pins_and_never_replays() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(true), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    let snapshots = SnapshotStore::new(&runtime.snapshot_root).unwrap();
    let pin = snapshots
        .publish_tree(&runtime.source, Kind::Resource, None)
        .unwrap();
    let snapshot_id = pin.snapshot.id.clone();
    let mut store = Store::open(&state.join("state")).unwrap();
    let revision = planner_core::config::revision(config(true).as_bytes());
    let asset_cache = root.path().join("asset-cache");
    let source =
        json!({"res_version":"fixture","client_version":"fixture","dependency_scope":"fixture"});
    let asset_id = planner_core::config::revision(&serde_json::to_vec(&source).unwrap());
    let asset_root = asset_cache
        .join("activity-assets/snapshots")
        .join(&asset_id);
    fs::create_dir_all(asset_root.join("images")).unwrap();
    let png = include_bytes!("../../planner-execution/tests/fixtures/pixel.png");
    fs::write(asset_root.join("images/fixture.png"), png).unwrap();
    let manifest = json!({"source":source,"assets":[{"id":"fixture.png","path":"images/fixture.png","sha256":planner_core::config::revision(png),"size":png.len(),"width":1,"height":1}]});
    let manifest = serde_json::to_vec(&manifest).unwrap();
    fs::write(asset_root.join("manifest.json"), &manifest).unwrap();
    fs::write(
        asset_root.join("READY"),
        planner_core::config::revision(&manifest),
    )
    .unwrap();
    let binding = Binding {
        activity_lifetimes: vec![],
        asset_dependencies: vec![planner_daemon::runtime::AssetDependency {
            cache: asset_cache.clone(),
            id: asset_id.clone(),
            budget: 1024,
        }],
        executor_request: None,
        business_manifest: Vec::new(),
        activity_scope: Vec::new(),
        diagnostics: Vec::new(),
        profile: "fixture".into(),
        emulator_name: "fixture".into(),
        dependencies: vec![Dependency {
            root: runtime.snapshot_root.clone(),
            id: snapshot_id.clone(),
        }],
        spec: None,
    };
    store
        .reserve_execution(
            "unknown",
            StoredRequest {
                action: "execution.run".into(),
                profile: Some("fixture".into()),
                idempotency_key: "unknown".into(),
                config_revision: revision,
                params: json!({}),
                latest_start_at: None,
            },
            0,
            json!(binding),
        )
        .unwrap();
    drop(store);
    drop(pin);
    let cloned = runtime.clone();
    let server = std::thread::spawn(move || {
        transport::run(
            Options {
                config: path,
                state_dir: state.clone(),
                web_port: None,
                web_address: None,
            },
            Some(cloned),
        )
        .unwrap()
    });
    let endpoint = wait_endpoint(&root.path().join("daemon"));
    assert_eq!(
        rpc(
            &endpoint,
            "operation.get",
            json!({"operation_id":"unknown"})
        )["result"]["status"],
        "recovery_required"
    );
    assert!(!snapshots.remove_unpinned(&snapshot_id).unwrap());
    let asset_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(
            asset_cache
                .join("activity-assets/.pins")
                .join(format!("{asset_id}.lock")),
        )
        .unwrap();
    assert!(
        fs2::FileExt::try_lock_exclusive(&asset_lock).is_err(),
        "recovery must reconstruct exported asset pin"
    );
    assert_eq!(runtime.starts.load(Ordering::SeqCst), 0);
    assert_eq!(
        rpc(
            &endpoint,
            "execution.run",
            json!({"profile":"fixture","idempotency_key":"new","tasks":[{"name":"Award","params":{}}]})
        )["error"]["code"],
        "conflict"
    );
    assert_eq!(
        rpc(
            &endpoint,
            "operation.cancel",
            json!({"operation_id":"unknown"})
        )["error"]["code"],
        "conflict"
    );
    assert_eq!(
        rpc(&endpoint, "alert.list", json!({}))["result"][0]["kind"],
        "recovery_required"
    );
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
    assert!(fs2::FileExt::try_lock_exclusive(&asset_lock).is_ok());
}
#[test]
fn sse_replays_durable_events_and_stop_requests_graceful_drain() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(false), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    let server = std::thread::spawn(move || {
        transport::run(
            Options {
                config: path,
                state_dir: state.clone(),
                web_port: None,
                web_address: None,
            },
            Some(runtime),
        )
        .unwrap()
    });
    let endpoint = wait_endpoint(&root.path().join("daemon"));
    let mut stream = TcpStream::connect(endpoint.address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET /events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nLast-Event-ID: 0\r\n\r\n",
        endpoint.address, endpoint.token
    )
    .unwrap();
    let mut bytes = vec![0; 8192];
    let n = stream.read(&mut bytes).unwrap();
    let mut text = String::from_utf8_lossy(&bytes[..n]).into_owned();
    while !text.contains("data: ") {
        let n = stream.read(&mut bytes).unwrap();
        text.push_str(&String::from_utf8_lossy(&bytes[..n]));
    }
    assert!(text.contains("text/event-stream"));
    assert!(text.contains("event: config"));
    drop(stream);
    assert_eq!(rpc(&endpoint, "daemon.stop", json!({}))["ok"], true);
    assert_eq!(server.join().unwrap(), 0);
}

#[test]
fn deadlines_are_checked_at_acceptance_and_again_before_worker_admission() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(true), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    let cloned = runtime.clone();
    let server = std::thread::spawn(move || {
        transport::run(
            Options {
                config: path,
                state_dir: state.clone(),
                web_port: None,
                web_address: None,
            },
            Some(cloned),
        )
        .unwrap()
    });
    let endpoint = wait_endpoint(&root.path().join("daemon"));
    let now = chrono::Utc::now().timestamp();
    let mut params = json!({"profile":"fixture","idempotency_key":"deadline","latest_start_at":now-1,"tasks":[{"name":"Award","params":{}}]});
    assert_eq!(
        rpc(&endpoint, "execution.run", params.clone())["error"]["code"],
        "deadline_exceeded"
    );
    params["latest_start_at"] = json!(now + 1);
    let ack = rpc(&endpoint, "execution.run", params.clone());
    let id = ack["result"]["operation_id"].as_str().unwrap();
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        rpc(&endpoint, "execution.run", params)["result"],
        ack["result"]
    );
    runtime.gate.store(false, Ordering::Release);
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "failed",
    );
    assert_eq!(runtime.admitted.load(Ordering::SeqCst), 0);
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
}

#[test]
fn control_client_rejects_remote_endpoints_and_never_follows_redirects() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let base = Endpoint {
        version: 1,
        address: "127.0.0.1:1".parse().unwrap(),
        token: planner_daemon::random_id(),
        pid: std::process::id(),
        started_at: chrono::Utc::now().to_rfc3339(),
        generation: planner_daemon::random_id(),
    };
    for address in ["192.0.2.1:1234", "127.0.0.2:1234", "127.0.0.1:0"] {
        let endpoint = Endpoint {
            address: address.parse().unwrap(),
            ..base.clone()
        };
        let path = root.path().join("control.json");
        fs::write(&path, serde_json::to_vec(&endpoint).unwrap()).unwrap();
        assert!(transport::endpoint(&path).is_err());
        assert!(client::request(&endpoint, "daemon.status", json!({})).is_err());
    }
    let destination = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    destination.set_nonblocking(true).unwrap();
    let source = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = Endpoint {
        address: match source.local_addr().unwrap() {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!(),
        },
        ..base
    };
    let target = destination.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = source.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut bytes = [0; 4096];
        let _ = socket.read(&mut bytes);
        write!(socket,"HTTP/1.1 302 Found\r\nLocation: http://{target}/capture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    assert!(client::request(&endpoint, "daemon.status", json!({})).is_err());
    server.join().unwrap();
    assert!(
        matches!(destination.accept(),Err(error)if error.kind()==std::io::ErrorKind::WouldBlock)
    );
}

#[test]
fn static_completion_freezes_attachments_retains_evidence_and_does_not_claim_business_success() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(true), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    runtime.gate.store(false, Ordering::Release);
    runtime.auto_complete.store(true, Ordering::Release);
    let cloned = runtime.clone();
    let clone_state = state.clone();
    let server = std::thread::spawn(move || {
        transport::run(
            Options {
                config: path,
                state_dir: clone_state,
                web_port: None,
                web_address: None,
            },
            Some(cloned),
        )
        .unwrap()
    });
    let endpoint = wait_endpoint(&state);
    let ack = rpc(
        &endpoint,
        "execution.run",
        json!({"profile":"fixture","idempotency_key":"complete","tasks":[{"name":"Award","params":{}}],"attachments":{"plan.json":"{\"frozen\":true}"}}),
    );
    let id = ack["result"]["operation_id"].as_str().unwrap();
    let result = until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "succeeded",
    );
    assert_eq!(result["result"]["result"]["business_verified"], false);
    assert_eq!(
        result["result"]["result"]["transport"]["outcome"],
        "chains_completed"
    );
    // Ephemeral work sandbox is cleaned up immediately on success, and no failure diagnostics are created.
    assert!(!state.join("work").join(id).exists());
    assert!(
        fs::read_dir(state.join("diagnostics"))
            .unwrap()
            .next()
            .is_none()
    );
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
}

#[test]
fn renamed_emulator_index_cannot_be_admitted_by_another_profile() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    let documents = planner_core::config::workspace::Documents {
        daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
        accounts: ["one", "two"]
            .into_iter()
            .map(|name| (name.into(), format!("name='{name}'\nenabled=true\n")))
            .collect(),
    };
    planner_core::config::publish_source(&path, &documents.encode().unwrap(), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    runtime.gate.store(false, Ordering::Release);
    let cloned = runtime.clone();
    let server = std::thread::spawn(move || {
        transport::run(
            Options {
                config: path,
                state_dir: state.clone(),
                web_port: None,
                web_address: None,
            },
            Some(cloned),
        )
        .unwrap()
    });
    let endpoint = wait_endpoint(&root.path().join("daemon"));
    let ack = rpc(
        &endpoint,
        "execution.run",
        json!({"profile":"one","idempotency_key":"first","tasks":[{"name":"Award","params":{}}]}),
    );
    let id = ack["result"]["operation_id"].as_str().unwrap();
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "running",
    );
    let other = rpc(
        &endpoint,
        "execution.run",
        json!({"profile":"two","idempotency_key":"second","tasks":[{"name":"Award","params":{}}]}),
    );
    let other_id = other["result"]["operation_id"].as_str().unwrap();
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":other_id}),
        |v| v["result"]["status"] == "failed",
    );
    assert_eq!(runtime.starts.load(Ordering::SeqCst), 1);
    rpc(&endpoint, "operation.cancel", json!({"operation_id":id}));
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "cancelled",
    );
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
}

#[test]
fn ctl_stop_accepts_lost_ack_only_after_the_exact_old_process_has_exited() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let port_file = root.path().join("port.txt");
    let source = root.path().join("ack_loss.c");
    fs::write(&source, include_str!("fixtures/ack_loss.c")).unwrap();
    let executable = root.path().join("ack_loss.exe");
    let compile = Command::new("cl.exe")
        .current_dir(root.path())
        .arg("/nologo")
        .arg(&source)
        .arg(format!("/Fe:{}", executable.display()))
        .arg("Ws2_32.lib")
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "fixture compilation failed: {}",
        String::from_utf8_lossy(&compile.stdout)
    );
    let child = Command::new(&executable)
        .arg(&port_file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut child = ChildGuard(child);
    let deadline = Instant::now() + Duration::from_secs(10);
    let port = loop {
        if let Ok(text) = fs::read_to_string(&port_file)
            && let Ok(port) = text.trim_start_matches('\u{feff}').trim().parse::<u16>()
        {
            break port;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    };
    let endpoint = Endpoint {
        version: 1,
        address: std::net::SocketAddrV4::new(std::net::Ipv4Addr::LOCALHOST, port),
        token: planner_daemon::random_id(),
        pid: child.0.id(),
        started_at: planner_daemon::security::pid_started_at(child.0.id()).unwrap(),
        generation: planner_daemon::random_id(),
    };
    let wrong = Endpoint {
        started_at: (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339(),
        ..endpoint.clone()
    };
    fs::write(
        root.path().join("control.json"),
        serde_json::to_vec(&wrong).unwrap(),
    )
    .unwrap();
    assert!(
        client::call(
            root.path(),
            "daemon.stop",
            json!({}),
            Duration::from_secs(1)
        )
        .is_err()
    );
    fs::write(
        root.path().join("control.json"),
        serde_json::to_vec(&endpoint).unwrap(),
    )
    .unwrap();
    let response = client::call(
        root.path(),
        "daemon.stop",
        json!({}),
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(response["ok"], true);
    assert_eq!(response["result"]["acknowledged"], false);
    assert!(child.0.wait().unwrap().success());
}

#[test]
fn explicit_account_observation_is_async_idempotent_across_revision_and_cancellable() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(true), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    let cloned = runtime.clone();
    let options = Options {
        config: path,
        state_dir: state.clone(),
        web_port: None,
        web_address: None,
    };
    let server = std::thread::spawn(move || transport::run(options, Some(cloned)).unwrap());
    let endpoint = wait_endpoint(&state);
    let params = json!({"profile":"fixture","idempotency_key":"account"});
    let accepted = rpc(&endpoint, "account.context.fetch", params.clone());
    assert_eq!(accepted["ok"], true);
    let id = accepted["result"]["operation_id"].as_str().unwrap();
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "running",
    );
    assert_eq!(rpc(&endpoint, "daemon.status", json!({}))["ok"], true);
    assert_eq!(
        rpc(
            &endpoint,
            "config.replace",
            replace_params(true, "account revision")
        )["ok"],
        true
    );
    assert_eq!(
        rpc(&endpoint, "account.context.fetch", params)["result"],
        accepted["result"]
    );
    assert_eq!(
        rpc(&endpoint, "operation.cancel", json!({"operation_id":id}))["ok"],
        true
    );
    until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "cancelled",
    );
    assert_eq!(runtime.account_calls.load(Ordering::SeqCst), 1);
    runtime.gate.store(false, Ordering::SeqCst);
    let accepted = rpc(
        &endpoint,
        "account.context.fetch",
        json!({"profile":"fixture","idempotency_key":"account-success"}),
    );
    let id = accepted["result"]["operation_id"].as_str().unwrap();
    let completed = until(
        &endpoint,
        "operation.get",
        json!({"operation_id":id}),
        |v| v["result"]["status"] == "succeeded",
    );
    assert_eq!(completed["result"]["result"]["inventory"]["fixture"], 1);
    assert!(completed["result"]["created_at"].is_number());
    assert!(completed["result"]["finished_at"].is_number());
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
}

#[test]
fn fragmented_http_requests_wait_for_headers_and_body_with_bounded_reads() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(false), None).unwrap();
    let state = root.path().join("daemon");
    let child = Command::new(env!("CARGO_BIN_EXE_planner-daemon"))
        .arg("run")
        .arg("--config")
        .arg(&path)
        .arg("--state-dir")
        .arg(&state)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _child = ChildGuard(child);
    let endpoint = wait_endpoint(&state);
    let body = br#"{"request_id":"fragmented","method":"daemon.status","params":{}}"#;
    let headers = format!(
        "POST /rpc HTTP/1.1\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        endpoint.token,
        body.len()
    );
    let response = |fragments: &[&[u8]], delay: Duration| {
        let mut stream = TcpStream::connect(endpoint.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        std::thread::scope(|scope| {
            let mut writer = stream.try_clone().unwrap();
            let sender = scope.spawn(move || {
                for fragment in fragments {
                    // A rejected request can close before a later fragment is sent.
                    if writer.write_all(fragment).is_err() {
                        break;
                    }
                    std::thread::sleep(delay);
                }
            });
            let mut response = String::new();
            if let Err(error) = stream.read_to_string(&mut response) {
                assert!(
                    matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset
                    ),
                    "HTTP response read: {error}"
                );
            }
            sender.join().unwrap();
            response
        })
    };
    for _ in 0..3 {
        let reply = response(
            &[
                &headers.as_bytes()[..10],
                &headers.as_bytes()[10..],
                &body[..10],
                &body[10..],
            ],
            Duration::from_millis(100),
        );
        assert!(
            reply.starts_with("HTTP/1.1 200 "),
            "fragmented HTTP status: {}",
            reply.lines().next().unwrap_or("missing")
        );
        let envelope: Value =
            serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(envelope["ok"], true);
        assert_eq!(envelope["request_id"], "fragmented");
    }
    let over_budget = format!(
        "POST /rpc HTTP/1.1\r\nAuthorization: Bearer {}\r\nContent-Length: 1048577\r\n\r\n",
        endpoint.token
    );
    assert!(response(&[over_budget.as_bytes()], Duration::ZERO).starts_with("HTTP/1.1 400 "));
    // An incomplete request still expires at the existing five-second read timeout.
    let started = Instant::now();
    assert!(
        response(&[headers.as_bytes(), &body[..10]], Duration::ZERO).starts_with("HTTP/1.1 400 ")
    );
    assert!(started.elapsed() >= Duration::from_secs(4));
    assert!(started.elapsed() < Duration::from_secs(8));
    assert_eq!(rpc(&endpoint, "daemon.status", json!({}))["ok"], true);
}

#[test]
fn stop_during_initialization_waits_for_the_real_daemon_exit() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    let state = root.path().join("state");
    fs::write(&config, support::daemon_config("web_port=0")).unwrap();
    let gate = fs::File::create(config.with_extension("toml.lock")).unwrap();
    fs2::FileExt::lock_exclusive(&gate).unwrap();
    let command = |action| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_planner-daemon"));
        cmd.arg(action)
            .arg("--config")
            .arg(&config)
            .arg("--state-dir")
            .arg(&state);
        cmd
    };
    let mut daemon = ChildGuard(command("run").spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    // run creates this directory after acquiring ownership and before reading config.
    while !state.join("work").is_dir() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!state.join("control.json").exists());
    let early = command("stop").args(["--timeout", "0"]).output().unwrap();
    assert!(!early.status.success());
    assert!(daemon.0.try_wait().unwrap().is_none());
    let mut stop = ChildGuard(command("stop").args(["--timeout", "15"]).spawn().unwrap());
    drop(gate);
    assert!(stop.0.wait().unwrap().success());
    assert!(daemon.0.try_wait().unwrap().is_some());
}

#[test]
fn embedded_web_stays_inside_daemon_and_cli_owns_lifecycle() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("config.toml");
    let state = root.path().join("state");
    std::fs::write(
        &config,
        support::daemon_config("web_host = '127.0.0.2'\nweb_port = 0\n"),
    )
    .unwrap();
    let cli = |action: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_planner-daemon"));
        command
            .arg(action)
            .arg("--config")
            .arg(&config)
            .arg("--state-dir")
            .arg(&state);
        if action == "stop" {
            command.arg("--force");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };

    struct Cleanup<'a>(&'a Path);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            let _ = client::call(self.0, "daemon.stop", json!({}), Duration::from_secs(30));
        }
    }
    let _cleanup = Cleanup(&state);
    let started = cli("start");
    assert_eq!(started["result"]["running"], true);
    let first = wait_endpoint(&state);
    let u = started["result"]["web_url"].as_str().unwrap();
    assert!(u.starts_with("http://127.0.0.2:"));
    assert!(first.address.ip().is_loopback());
    let origin = u.split("/maa-fullauto/").next().unwrap();
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .build()
        .unwrap();

    let response = http.get(u).send().unwrap().error_for_status().unwrap();
    assert_eq!(
        response.headers()["content-security-policy"],
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'"
    );
    let index = response.text().unwrap();
    assert!(index.contains("MAA Full Auto"));
    assert_eq!(
        http.get(u)
            .header("Host", "planner.example.test")
            .send()
            .unwrap()
            .status(),
        403
    );
    for (asset, mime) in [
        ("schema.js", "text/javascript"),
        ("rpc.js", "text/javascript"),
        ("ui.js", "text/javascript"),
        ("views-dispatch.js", "text/javascript"),
        ("views-dashboard.js", "text/javascript"),
        ("views-planning.js", "text/javascript"),
        ("views-accounts.js", "text/javascript"),
        ("views-system.js", "text/javascript"),
        ("app.js", "text/javascript"),
        ("app.css", "text/css"),
    ] {
        assert!(index.contains(&format!("\"{asset}\"")));
        for prefix in ["", "preview/"] {
            let response = http
                .get(format!("{u}{prefix}{asset}"))
                .send()
                .unwrap()
                .error_for_status()
                .unwrap();
            assert_eq!(
                response.headers()["content-type"]
                    .to_str()
                    .unwrap()
                    .split(';')
                    .next(),
                Some(mime)
            );
            assert!(!response.bytes().unwrap().is_empty());
        }
    }
    let call = |method, supplied_origin| {
        http.post(format!("{origin}/maa-fullauto/daemon/rpc"))
            .header("Origin", supplied_origin)
            .header("Content-Type", "application/json; charset=utf-8")
            .json(&json!({"request_id":"browser-test","method":method,"params":{}}))
            .send()
            .unwrap()
    };
    assert_eq!(
        call("config.summary", "http://example.invalid").status(),
        403
    );
    assert_eq!(
        call("alert.list", origin).json::<Value>().unwrap()["result"],
        json!([])
    );
    assert_eq!(
        call("daily.override.list", origin).json::<Value>().unwrap()["result"]["overrides"],
        json!([])
    );
    assert_eq!(
        call("daily.followup.list", origin).json::<Value>().unwrap()["result"]["followups"],
        json!([])
    );
    let summary = call("config.summary", origin).json::<Value>().unwrap();
    assert_eq!(summary["result"]["profiles"], json!([]));
    let status = call("startup.get", origin).json::<Value>().unwrap();
    assert!(status["result"]["enabled"].is_boolean(), "{status}");
    assert!(status["result"]["writable"].is_boolean(), "{status}");
    let startup = http
        .post(format!("{origin}/maa-fullauto/daemon/rpc"))
        .header("Origin", origin)
        .json(
            &json!({"request_id":"browser-test","method":"startup.set","params":{"policy":"boot"}}),
        )
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert_eq!(startup["error"]["code"], "invalid_request");

    let stop = http
        .post(format!("{u}api/rpc"))
        .header("Origin", origin)
        .json(&json!({"request_id":"browser-stop","method":"daily.stop",
            "params":{"profile":"fixture","occurrence_id":"missing"}}))
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert_eq!(stop["error"]["message"], "未找到该账号的这次日程。");
    assert_eq!(
        call("daemon.stop", origin).json::<Value>().unwrap()["error"]["code"],
        "not_found"
    );
    assert_eq!(rpc(&first, "daemon.status", json!({}))["ok"], true);
    let parameterized_control = http
        .post(format!("http://{}/rpc", first.address))
        .bearer_auth(&first.token)
        .header("Content-Type", "Application/JSON; charset=utf-8")
        .json(&json!({"request_id":"parameterized-control","method":"daemon.status","params":{}}))
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .unwrap();
    assert_eq!(parameterized_control["ok"], true);
    assert_ne!(cli("restart")["result"]["generation"], first.generation);
    assert_eq!(cli("stop")["result"]["stopped"], true);
    assert!(!state.join("control.json").exists());

    // A crashed daemon leaves its published endpoint in place.
    std::fs::write(
        state.join("control.json"),
        serde_json::to_vec(&first).unwrap(),
    )
    .unwrap();
    assert_eq!(cli("stop")["result"]["stopped"], true);
    assert_ne!(cli("restart")["result"]["generation"], first.generation);
    assert_eq!(cli("stop")["result"]["stopped"], true);
}

#[test]
fn daemon_status_remains_available_when_quarantined_plan_exceeds_http_budget() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(false), None).unwrap();
    let state = root.path().join("daemon");
    let mut store = Store::open(&state.join("state")).unwrap();
    let revision = planner_core::config::revision(config(false).as_bytes());
    store
        .admit(
            "large-quarantined-plan",
            StoredRequest {
                action: "fixture".into(),
                profile: Some("fixture".into()),
                idempotency_key: "large-plan".into(),
                config_revision: revision,
                params: json!({"frozen_plan":"x".repeat(5*1024*1024)}),
                latest_start_at: None,
            },
            1,
        )
        .unwrap();
    let mut operation = store
        .quarantine("large-quarantined-plan", "preserve evidence")
        .unwrap();
    operation.result =
        Some(json!({"attempt_id":"large-child","business_outcome":"y".repeat(5*1024*1024)}));
    store
        .commit_control(
            &[],
            &[planner_core::state::OperationChange {
                operation,
                expected: Some(planner_core::state::Status::RecoveryRequired),
                at: 2,
            }],
            &[],
        )
        .unwrap();
    drop(store);
    let options = Options {
        config: path,
        state_dir: state.clone(),
        web_port: None,
        web_address: None,
    };
    let runtime = fixture(root.path());
    let server = std::thread::spawn(move || transport::run(options, Some(runtime)).unwrap());
    let endpoint = wait_endpoint(&state);
    let status = rpc(&endpoint, "daemon.status", json!({}));
    assert_eq!(status["ok"], true);
    assert!(serde_json::to_vec(&status).unwrap().len() < 65536);
    let operation = &status["result"]["operations"][0];
    assert_eq!(operation["id"], "large-quarantined-plan");
    assert_eq!(operation["status"], "recovery_required");
    assert_eq!(operation["details_available"], true);
    assert_eq!(operation["result"], json!({"attempt_id":"large-child"}));
    assert!(operation["request"]["params"].is_null());
    assert_eq!(rpc(&endpoint, "daemon.stop", json!({}))["ok"], true);
    assert_eq!(server.join().unwrap(), 0);
    let store = Store::open(&state.join("state")).unwrap();
    assert_eq!(
        store
            .get("large-quarantined-plan")
            .unwrap()
            .unwrap()
            .request
            .params["frozen_plan"]
            .as_str()
            .unwrap()
            .len(),
        5 * 1024 * 1024
    );
}

#[test]
fn alerts_broadcast_online_without_sse_id_or_durable_backlog() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    planner_core::config::publish_source(&path, &config(false), None).unwrap();
    let state = root.path().join("daemon");
    let runtime = fixture(root.path());
    let server_path = path.clone();
    let server = std::thread::spawn(move || {
        transport::run(
            Options {
                config: server_path,
                state_dir: state,
                web_port: Some(0),
                web_address: None,
            },
            Some(runtime),
        )
        .unwrap()
    });
    let endpoint = wait_endpoint(&root.path().join("daemon"));
    let mut stream = TcpStream::connect(endpoint.address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET /events HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n\r\n",
        endpoint.address, endpoint.token
    )
    .unwrap();
    let mut reader = std::io::BufReader::new(stream);
    use std::io::BufRead;
    let mut line = String::new();
    loop {
        line.clear();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
    }
    let status = rpc(&endpoint, "daemon.status", json!({}));
    let web_url = status["result"]["web_url"].as_str().unwrap();
    let origin = web_url.split("/maa-fullauto/").next().unwrap();
    let browser = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let log_events = format!("{origin}/maa-fullauto/daemon/log-events");
    assert_eq!(
        browser
            .get(&log_events)
            .header("Sec-Fetch-Site", "cross-site")
            .send()
            .unwrap()
            .status(),
        403
    );
    let logs = browser
        .get(log_events)
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(logs.headers()["content-type"], "text/event-stream");
    let mut logs = std::io::BufReader::new(logs);
    fs::write(&path, "broken = [").unwrap();
    assert_eq!(
        rpc(&endpoint, "config.reload", json!({}))["error"]["code"],
        "invalid_config"
    );
    assert_eq!(
        rpc(&endpoint, "daemon.status", json!({}))["result"]["config_valid"],
        true
    );
    until(&endpoint, "alert.list", json!({}), |v| {
        v["result"].as_array().is_some_and(|v| !v.is_empty())
    });
    let started = Instant::now();
    let mut frame = String::new();
    loop {
        assert!(started.elapsed() < Duration::from_secs(10));
        line.clear();
        reader.read_line(&mut line).unwrap();
        frame.push_str(&line);
        if line == "\n" {
            if frame.contains("event: alert\n") {
                break;
            }
            frame.clear();
        }
    }
    assert!(!frame.lines().any(|l| l.starts_with("id:")));
    assert!(frame.contains("\"sequence\":0"));
    assert!(
        rpc(&endpoint, "event.list", json!({}))["result"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["kind"] != "alert")
    );
    let mut log_event = String::new();
    logs.read_line(&mut log_event).unwrap();
    assert_eq!(log_event, "event: logs\n");
    drop(logs);
    // Current-condition queries are independent of replay and clear when the condition ends.
    rpc(&endpoint, "config.replace", replace_params(false, ""));
    until(&endpoint, "alert.list", json!({}), |v| {
        v["result"] == json!([])
    });
    drop(reader);
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
    let store = Store::open(&root.path().join("daemon/state")).unwrap();
    assert!(store.facts("alert").unwrap().is_empty());
    assert!(
        store
            .events(0, 1000)
            .unwrap()
            .iter()
            .all(|e| e.kind != "alert")
    );
}

#[test]
fn web_saves_apply_immediately_and_external_profile_edits_require_reload() {
    let _guard = LOCK.lock().unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config.toml");
    fs::write(
        &path,
        support::daemon_config("execution_timeout=1234\nweb_trust_loopback_proxy=true\n"),
    )
    .unwrap();
    fs::create_dir(root.path().join("profiles")).unwrap();
    fs::write(
        root.path().join("profiles/fixture.toml"),
        "name='fixture'\nenabled=false\n[fight]\nmedicine=3\n",
    )
    .unwrap();
    let state = root.path().join("daemon");
    Store::open(&state.join("state"))
        .unwrap()
        .put_fact("daily.pause", "removed", None, json!({"paused":true}))
        .unwrap();
    let runtime = fixture(root.path());
    let server = std::thread::spawn(move || {
        transport::run(
            Options {
                config: path,
                state_dir: state,
                web_port: Some(0),
                web_address: None,
            },
            Some(runtime),
        )
        .unwrap()
    });
    let endpoint = wait_endpoint(&root.path().join("daemon"));
    let status = rpc(&endpoint, "daemon.status", json!({}));
    let origin = status["result"]["web_url"]
        .as_str()
        .unwrap()
        .split("/maa-fullauto/")
        .next()
        .unwrap();
    let http = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let call = |method: &str, params: Value| {
        http.post(format!("{origin}/api/rpc"))
            .header("Host", "planner.example.test")
            .header("Origin", "https://planner.example.test")
            .json(&json!({"request_id":"split-config-test","method":method,"params":params}))
            .send()
            .unwrap()
            .json::<Value>()
            .unwrap()
    };
    // The gateway strips its mount prefix and preserves the public browser origin.
    for (path, mime) in [
        ("/?from=gateway", "text/html"),
        ("/index.html", "text/html"),
        ("/preview/", "text/html"),
        ("/preview/index.html", "text/html"),
        ("/schema.js", "text/javascript"),
        ("/preview/views-dispatch.js", "text/javascript"),
        ("/preview/views-dashboard.js", "text/javascript"),
        ("/preview/views-system.js", "text/javascript"),
        ("/preview/app.css", "text/css"),
        ("/api/log-events", "text/event-stream"),
    ] {
        let response = http
            .get(format!("{origin}{path}"))
            .header("Host", "planner.example.test")
            .header("Origin", "https://planner.example.test")
            .header("X-Forwarded-For", "203.0.113.1")
            .header("X-Forwarded-For", "198.51.100.2")
            .send()
            .unwrap();
        assert_eq!(response.status(), 200, "{path}");
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with(mime)
        );
        if mime == "text/html" {
            let html = response.text().unwrap();
            let preview = path.starts_with("/preview/");
            assert_eq!(html.contains("<html data-preview "), preview);
            if preview {
                let data = html
                    .split_once("data-policy='")
                    .unwrap()
                    .1
                    .split_once("'")
                    .unwrap()
                    .0;
                let policy: Value = serde_json::from_str(data).unwrap();
                assert_eq!(policy["core"]["Recruit"]["times"], 4);
                assert_eq!(policy["inventory"]["chips"], 20);
            }
        }
    }
    let preview = http
        .get(format!("{origin}/preview"))
        .header("Host", "planner.example.test")
        .send()
        .unwrap();
    assert_eq!(preview.headers()["location"], "preview/");
    let before = call("config.summary", json!({}));
    assert_eq!(before["result"]["profiles"][0]["schemes"], json!([]));
    assert_eq!(before["result"]["orphanProfiles"], json!(["removed"]));
    let orphan_auth = std::path::Path::new(
        before["result"]["settings"]["authDirectory"]
            .as_str()
            .unwrap(),
    )
    .join("removed.json");
    fs::create_dir_all(orphan_auth.parent().unwrap()).unwrap();
    fs::write(&orphan_auth, b"orphan fixture").unwrap();
    let protected = call(
        "profile.delete",
        json!({"name":"fixture","orphanOnly":true,"expected_revision":before["result"]["revision"]}),
    );
    assert_eq!(protected["error"]["code"], "conflict");
    let cleaned = call(
        "profile.delete",
        json!({"name":"removed","orphanOnly":true,"expected_revision":before["result"]["revision"]}),
    );
    assert_eq!(cleaned["ok"], true, "{cleaned}");
    assert_eq!(cleaned["result"]["orphanProfiles"], json!([]));
    assert!(!orphan_auth.exists());
    let original = before["result"]["profiles"][0]["configuration"].clone();
    assert_eq!(original["fight"]["medicine"], 3);
    let mut profile = original.clone();
    profile["fight"]["medicine"] = json!(9);
    profile["schemes"] = json!([
        {"id":"早班","tasks":["rewards","recruit"]},
        {"id":"evening","tasks":["recruit"]}
    ]);
    let saved = call(
        "profile.save",
        json!({"originalName":"fixture","profile":profile,"expected_revision":cleaned["result"]["revision"]}),
    );
    assert_eq!(saved["ok"], true, "{saved}");
    assert_eq!(
        saved["result"]["profiles"][0]["schemes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        saved["result"]["profiles"][0]["configuration"]["fight"]["medicine"],
        9
    );

    let mut late = original;
    late["character"] = json!("后保存");
    assert_eq!(
        call(
            "profile.save",
            json!({"originalName":"fixture","profile":late,"expected_revision":before["result"]["revision"]})
        )["error"]["code"],
        "conflict"
    );
    let saved = call(
        "profile.save",
        json!({"originalName":"fixture","profile":late,"expected_revision":saved["result"]["revision"]}),
    );
    assert_eq!(saved["ok"], true, "{saved}");
    assert_eq!(saved["result"]["profiles"][0]["schemes"], json!([]));
    assert_eq!(
        saved["result"]["profiles"][0]["configuration"]["fight"]["medicine"],
        3
    );
    assert_eq!(saved["result"]["profiles"][0]["characterName"], "后保存");

    let mut settings = before["result"]["settings"]["configuration"].clone();
    settings["maintenance_time"] = json!("12:00");
    let saved = call(
        "settings.save",
        json!({"settings":settings,"expected_revision":saved["result"]["revision"]}),
    );
    assert_eq!(saved["ok"], true, "{saved}");
    assert_eq!(saved["result"]["settings"]["maintenanceTime"], "12:00");
    assert_eq!(
        saved["result"]["settings"]["configuration"]["execution_timeout"],
        1234
    );
    assert_eq!(saved["result"]["profiles"][0]["characterName"], "后保存");
    let config = rpc(&endpoint, "config.get", json!({}));
    assert!(
        !config["result"]["toml"]
            .as_str()
            .unwrap()
            .contains("schema")
    );
    let profile_path = root.path().join("profiles/fixture.toml");
    let raw = fs::read_to_string(&profile_path).unwrap();
    assert!(!raw.contains("emulator"));
    assert!(!raw.contains("params"));
    let mut external: toml::Table = toml::from_str(&raw).unwrap();
    external.insert("character".into(), "updated".into());
    fs::write(&profile_path, toml::to_string(&external).unwrap()).unwrap();
    // More than one interval of the former file scanner.
    std::thread::sleep(Duration::from_millis(1200));
    let before_reload = call("config.summary", json!({}));
    assert_eq!(
        before_reload["result"]["revision"],
        saved["result"]["revision"]
    );
    assert_eq!(
        before_reload["result"]["profiles"][0]["characterName"],
        "后保存"
    );
    assert_eq!(
        call(
            "profile.save",
            json!({"originalName":"fixture","profile":late,"expected_revision":saved["result"]["revision"]})
        )["error"]["code"],
        "conflict"
    );
    let reloaded = rpc(&endpoint, "config.reload", json!({}));
    assert_eq!(reloaded["ok"], true, "{reloaded}");
    assert_ne!(reloaded["result"]["revision"], saved["result"]["revision"]);
    let fresh = call("config.summary", json!({}));
    assert_eq!(fresh["result"]["profiles"][0]["characterName"], "updated");
    let mut graph = fresh["result"]["planning"].clone();
    graph["queues"] = json!([{"id":"shift","rounds":2,"accounts":[]}]);
    let write = json!({"expected_revision":fresh["result"]["revision"],"planning":graph});
    let calendar = call("planning.save", write.clone());
    assert_eq!(calendar["ok"], true, "{calendar}");
    assert_eq!(calendar["result"]["planning"]["queues"][0]["id"], "shift");
    assert_eq!(call("planning.save", write)["error"]["code"], "conflict");
    let mut profile = fresh["result"]["profiles"][0]["configuration"].clone();
    profile["name"] = json!("renamed");
    let auth_dir = std::path::Path::new(
        fresh["result"]["settings"]["authDirectory"]
            .as_str()
            .unwrap(),
    );
    fs::create_dir_all(auth_dir).unwrap();
    let original_auth = auth_dir.join("fixture.json");
    let renamed_auth = auth_dir.join("renamed.json");
    fs::write(&original_auth, b"credential fixture").unwrap();
    let renamed = call(
        "profile.save",
        json!({"originalName":"fixture","profile":profile,"savedAuthPath":original_auth,"expected_revision":calendar["result"]["revision"]}),
    );
    assert_eq!(renamed["ok"], true, "{renamed}");
    assert!(!profile_path.exists());
    assert!(root.path().join("profiles/renamed.toml").exists());
    assert!(!original_auth.exists());
    assert_eq!(
        renamed["result"]["profiles"][0]["savedAuthPath"],
        json!(renamed_auth)
    );
    let deleted = call(
        "profile.delete",
        json!({"name":"renamed","expected_revision":renamed["result"]["revision"]}),
    );
    assert_eq!(deleted["ok"], true, "{deleted}");
    assert_eq!(deleted["result"]["profiles"], json!([]));
    assert!(!renamed_auth.exists());
    rpc(&endpoint, "daemon.stop", json!({}));
    assert_eq!(server.join().unwrap(), 0);
    let store = planner_core::state::Store::open(&root.path().join("daemon/state")).unwrap();
    assert!(store.configuration_revisions().unwrap().is_empty());
}
