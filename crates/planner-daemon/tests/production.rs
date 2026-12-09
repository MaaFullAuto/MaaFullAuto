#![cfg(windows)]
use planner_daemon::{
    daily::{Definition, FrozenFile},
    production::{CopilotSource, frozen_sources},
};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::http::{Client, Method, Request, Response};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
type WireRecord = (String, String, Vec<u8>);
struct Wire {
    address: String,
    seen: Mutex<Vec<WireRecord>>,
}
impl Client for Wire {
    fn send(&self, r: &Request) -> planner_runtime::Result<Response> {
        let path = r.url.strip_prefix("https://prts.maa.plus").unwrap();
        self.seen.lock().unwrap().push((
            format!("{:?}", r.method),
            path.into(),
            r.body.clone().unwrap_or_default(),
        ));
        let method = match r.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
        };
        let mut builder = reqwest::blocking::Client::new()
            .request(method, format!("{}{path}", self.address))
            .timeout(r.timeout);
        for (k, v) in &r.headers {
            builder = builder.header(k, v);
        }
        if let Some(body) = &r.body {
            builder = builder.body(body.clone());
        }
        let response = builder.send()?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap().into()))
            .collect();
        let mut body = vec![];
        response.take(r.max_body + 1).read_to_end(&mut body)?;
        Ok(Response {
            status,
            url: r.url.clone(),
            headers,
            body,
        })
    }
}
fn server(bodies: Vec<Value>) -> (Wire, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        for body in bodies {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut bytes = vec![];
            let mut buffer = [0; 2048];
            let split = loop {
                let n = socket.read(&mut buffer).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
                if let Some(position) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    break position + 4;
                }
            };
            let headers = String::from_utf8_lossy(&bytes[..split]);
            let count = headers
                .lines()
                .find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            while bytes.len() < split + count {
                let n = socket.read(&mut buffer).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buffer[..n]);
            }
            let data = serde_json::to_vec(&json!({"status_code":200,"data":body})).unwrap();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n",data.len()).unwrap();
            socket.write_all(&data).unwrap();
        }
    });
    (
        Wire {
            address,
            seen: Mutex::new(vec![]),
        },
        thread,
    )
}
#[test]
fn public_copilot_sources_use_real_post_and_get_without_account_or_stale_fallback() {
    let (client, server) = server(vec![
        json!({"data":[{"id":1,"name":"测试活动合集","creator_id":"7661"}],"has_next":false}),
        json!({"copilot_ids":[10]}),
        json!({"content":"{\"stage_name\":\"stage_x\",\"actions\":[],\"opers\":[]}"}),
        json!({"data":[{"id":11,"uploader_id":7661,"available":true,"content":"{\"stage_name\":\"camp_r_01\"}"}],"has_next":false}),
        json!({"id":11,"uploader_id":7661,"available":true,"content":"{\"stage_name\":\"camp_r_01\",\"actions\":[],\"opers\":[]}"}),
        json!({"data":[{"id":1,"name":"bad author","creator_id":"other"}],"has_next":false}),
    ]);
    let cancel = Cancellation::new();
    let mut source = CopilotSource::new(&client, &cancel);
    let mut snapshot = source.collections().unwrap();
    source.fill_sets(&mut snapshot, &[1]).unwrap();
    assert!(snapshot.scripts.contains_key(&10));
    let rescue = source
        .rescue_script("camp_r_01", &std::collections::BTreeSet::new())
        .unwrap()
        .unwrap();
    assert_eq!(rescue.document["stage_name"], "camp_r_01");
    assert!(source.collections().is_err());
    server.join().unwrap();
    let seen = client.seen.lock().unwrap();
    assert_eq!(
        (&seen[0].0, &seen[0].1),
        (&"Post".to_string(), &"/set/query".to_string())
    );
    let body: Value = serde_json::from_slice(&seen[0].2).unwrap();
    assert_eq!(
        body,
        json!({"page":1,"limit":50,"creator_id":"7661","only_following":false,"desc":true})
    );
    assert!(seen[3].1.contains("levelKeyword=camp_r_01"));
    assert!(seen[3].1.contains("uploaderId=7661"));
}
struct Never(AtomicUsize);
impl Client for Never {
    fn send(&self, _: &Request) -> planner_runtime::Result<Response> {
        self.0.fetch_add(1, Ordering::SeqCst);
        panic!("cancelled preparation sent HTTP");
    }
}
#[test]
fn reopen_lookup_downloads_only_an_exact_stage_and_difficulty_candidate() {
    let document = |stage: &str, difficulty| {
        json!({"stage_name":stage,"difficulty":difficulty,"actions":[],"opers":[{"name":"fixture operator"}]}).to_string()
    };
    let (client, listener) = server(vec![
        json!({"data":[
            {"id":10,"uploader_id":7661,"available":true,"content":document("other_stage",2)},
            {"id":11,"uploader_id":"7661","available":true,"content":document("exact_stage",1)},
            {"id":12,"uploader_id":"7661","available":true,"content":document("exact_stage",3)}
        ],"has_next":false}),
        json!({"id":12,"uploader_id":"7661","available":true,"content":document("exact_stage",3)}),
    ]);
    let cancel = Cancellation::new();
    let (script, support) = CopilotSource::new(&client, &cancel)
        .reopen_script(
            "exact_stage",
            true,
            &std::collections::BTreeSet::from(["fixture operator".into()]),
        )
        .unwrap()
        .unwrap();
    assert_eq!((script.id, support), (12, 0));
    listener.join().unwrap();
    let seen = client.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[0].1.contains("levelKeyword=exact_stage"));
    assert_eq!(seen[1].1, "/copilot/get/12");
}
#[test]
fn cancellation_prevents_any_public_request() {
    let client = Never(AtomicUsize::new(0));
    let cancel = Cancellation::new();
    cancel.cancel();
    assert!(CopilotSource::new(&client, &cancel).collections().is_err());
    assert_eq!(client.0.load(Ordering::SeqCst), 0);
}
#[test]
fn frozen_planning_sources_reject_changed_copy_without_reading_changed_original() {
    let dir = tempfile::tempdir().unwrap();
    let original = dir.path().join("plan.json");
    let copy = dir.path().join("frozen.data");
    let bytes = b"{\"plans\":[]}";
    std::fs::write(&original, bytes).unwrap();
    std::fs::write(&copy, bytes).unwrap();
    let schedule = account_scheme(dir.path(), "tasks=['rewards']")
        .config
        .schedules
        .remove(0);
    let definition = Definition {
        profile: None,
        inline_id: None,
        schedule,
        files: vec![FrozenFile {
            original: original.clone(),
            path: copy.clone(),
            sha256: planner_core::config::revision(bytes),
        }],
        frozen: true,
    };
    std::fs::write(&original, b"{\"changed\":true}").unwrap();
    let source = frozen_sources(&definition, &Cancellation::new()).unwrap();
    assert_eq!(source.documents[&original], json!({"plans":[]}));
    std::fs::write(copy, b"{\"changed\":true}").unwrap();
    assert!(frozen_sources(&definition, &Cancellation::new()).is_err());
}

#[test]
fn malformed_first_collection_does_not_hide_later_valid_candidate() {
    let (client, server) = server(vec![
        json!({"copilot_ids":["broken"]}),
        json!({"copilot_ids":[9]}),
        json!({"content":"{\"stage_name\":\"stage_x\",\"actions\":[],\"opers\":[]}"}),
    ]);
    let cancel = Cancellation::new();
    let mut source = CopilotSource::new(&client, &cancel);
    let mut snapshot = planner_planning::copilot::CopilotSnapshot::default();
    source.fill_sets(&mut snapshot, &[1, 2]).unwrap();
    server.join().unwrap();
    assert!(snapshot.failures.contains_key("set:1"));
    assert_eq!(snapshot.sets[&2]["copilot_ids"], json!([9]));
    assert!(snapshot.scripts.contains_key(&9));
    assert!(snapshot.set(1, &mut Default::default()).is_err());
    assert_eq!(snapshot.set(2, &mut Default::default()).unwrap().len(), 1);
}

fn observation(at: i64) -> planner_daemon::account::Observation {
    planner_daemon::account::Observation {
        profile: "p".into(),
        character_name: "c".into(),
        fetched_at: at + 1,
        store_ts: at,
        info: skland_api::CharacterInfo {
            name: "c".into(),
            uid: "1".into(),
            cultivate: json!({}),
            player_info: json!({"status":{"storeTs":at}}),
        },
    }
}
#[test]
fn account_barrier_requires_actual_store_ts() {
    use planner_daemon::production::validate_account;
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-14T08:00:00+08:00")
        .unwrap()
        .timestamp();
    let mut account = observation(now - 50);
    assert!(validate_account(&account, "p", Some(now - 50), now).is_err());
    assert!(validate_account(&account, "p", Some(now - 51), now).is_ok());
    account.store_ts += 1;
    assert!(validate_account(&account, "p", None, now).is_err());
}

#[test]
fn report_preserves_business_results_and_distinguishes_known_disconnects() {
    use planner_execution::{
        BusinessResult, BusinessStatus, EvidenceRef, ExecutionOutcome, ExecutionStatus,
    };
    use planner_planning::daily::{AdmittedBusiness, BusinessKind, BusinessScope, PreparedState};
    let manifest = vec![AdmittedBusiness {
        id: "task:0".into(),
        kind: BusinessKind::Configured {
            task_index: 0,
            task_type: "Fight".into(),
        },
        scope: BusinessScope::Occurrence,
        state: PreparedState::Ready,
        dependencies: vec![],
    }];
    let outcome = ExecutionOutcome {
        attempt_id: "a".into(),
        status: ExecutionStatus::Failed,
        businesses: vec![BusinessResult {
            id: "task:0".into(),
            status: BusinessStatus::Failed,
            reason: "known failure".into(),
            task_ids: vec![1],
            evidence: vec![EvidenceRef {
                log: "callbacks.jsonl".into(),
                line: 1,
                observed_at_ms: 1,
            }],
            details: json!({}),
        }],
        ledger: vec![],
        callback_logs: vec![],
        interrupted_businesses: vec![],
        reason: None,
    };
    let report =
        planner_daemon::production::business_report(outcome.clone(), &manifest, "frozen-plan")
            .unwrap();
    assert!(report.tasks[0].retryable);
    for reason in [
        "core_patch_required:originium_shard_recipe",
        "core_patch_required:use_stone",
        "core_patch_required:event_shop_result",
    ] {
        let mut unsupported = outcome.clone();
        unsupported.businesses[0].reason = reason.into();
        unsupported.businesses[0].task_ids.clear();
        unsupported.businesses[0].evidence.clear();
        let report =
            planner_daemon::production::business_report(unsupported, &manifest, "frozen-plan")
                .unwrap();
        assert_eq!(
            report.tasks[0].status,
            planner_daemon::daily::BusinessState::Failed
        );
        assert_eq!(report.tasks[0].reason.as_deref(), Some(reason));
        assert!(!report.tasks[0].retryable);
        assert!(!report.recovery_required);
    }
    let mut interrupted = outcome;
    interrupted.status = ExecutionStatus::Disconnected;
    interrupted.businesses[0].status = BusinessStatus::Unknown;
    let report =
        planner_daemon::production::business_report(interrupted, &manifest, "frozen-plan").unwrap();
    assert!(!report.tasks[0].retryable);
    assert!(!report.recovery_required);
    assert_eq!(
        report.tasks[0].status,
        planner_daemon::daily::BusinessState::Unknown
    );
    assert_eq!(report.outcome.unwrap().businesses[0].task_ids, [1]);
}

fn compile_c(root: &std::path::Path, name: &str, source: &str, dll: bool) -> std::path::PathBuf {
    let path = root.join(format!("{name}.c"));
    std::fs::write(&path, source).unwrap();
    let output_path = root.join(format!("{name}.{}", if dll { "dll" } else { "exe" }));
    let mut command = std::process::Command::new("cl.exe");
    command.current_dir(root).args(["/nologo", "/utf-8"]);
    if dll {
        command.arg("/LD");
    }
    let output = command
        .arg(path)
        .arg(format!("/Fe:{}", output_path.display()))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output_path
}
struct Device(std::process::Child);
fn executor_binary() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_planner-daemon"))
}
impl Drop for Device {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
#[test]
fn real_executor_adapter_keeps_failed_report_and_disconnect_evidence_after_process_exit() {
    use planner_daemon::{
        production::{Environment, ManagedExecutor, PlanningData, assemble},
        runtime::ManagedWorker,
    };
    use planner_runtime::{core::RunSpec, worker::Event};
    use std::{
        collections::BTreeMap,
        fs,
        path::Path,
        time::{Duration, Instant},
    };
    let executor = executor_binary();
    let root = tempfile::tempdir().unwrap();
    let library_root = root.path().join("library");
    fs::create_dir(&library_root).unwrap();
    let library = compile_c(
        &library_root,
        "fake_core",
        include_str!("../../planner-execution/tests/fixtures/fake_core.c"),
        true,
    );
    let device_root = root.path().join("device");
    fs::create_dir(&device_root).unwrap();
    let executable = compile_c(
        &device_root,
        "MuMuNxDevice",
        "#include <windows.h>\nint main(void){Sleep(60000);return 0;}\n",
        false,
    );
    let adb = compile_c(
        &device_root,
        "fixture-adb",
        "int main(void){return 0;}",
        false,
    );
    let mut device = Device(
        std::process::Command::new(executable)
            .args(["-v", "4242"])
            .spawn()
            .unwrap(),
    );
    for mode in ["failed", "disconnect", "nonzero", "production"] {
        let attempt = root.path().join(mode);
        fs::create_dir(&attempt).unwrap();
        planner_daemon::security::checked_directory(&attempt).unwrap();
        let scheme = if mode == "production" {
            write_base_plan(&attempt);
            "tasks=['infrast']\n[schemes.infrast]\nfile='fixed.json'\nplan_index=0"
        } else {
            "tasks=['rewards']"
        };
        let config = account_scheme(&attempt, scheme);
        let mut request = planner_daemon::production::preview_request(
            &config,
            "p",
            &config.config.schedules[0].id,
            2000,
            &Default::default(),
            &attempt,
        )
        .unwrap();
        // This fake DLL exercises one business and its adapter receipts in isolation.
        let schedule = &mut request.occurrence.definition.schedule;
        schedule.session = Default::default();
        if mode != "production" {
            schedule.tasks[0].params.insert("mode".into(), mode.into());
        }
        request.attempt_id = mode.into();
        let base = attempt.join("shared/base/resource");
        let nav = attempt.join("shared/navigation");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(nav.join("resource")).unwrap();
        fs::write(base.join("tasks.json"), b"{}").unwrap();
        fs::write(base.join("version.json"), b"{}").unwrap();
        fs::write(nav.join("resource/tasks.json"), b"{}").unwrap();
        let environment = Environment {
            pins: vec![],
            snapshots_root: attempt.join("snapshots"),
            cache: attempt.join("cache"),
            library: library.clone(),
            core_version: "6.23.3+patches.8".into(),
            base_resource: base,
            navigation_root: nav,
            activity: planner_planning::activity::ActivityData {
                side_stories: vec![],
                resource_collection: None,
                mini_games: vec![],
            },
        };
        let data = PlanningData {
            graph_assets: Default::default(),
            switch_account_name: None,
            source_issues: vec![],
            account: None,
            catalog: None,
            activity: environment.activity.clone(),
            copilot: Default::default(),
            navigation: BTreeMap::new(),
            asset_pins: vec![],
            sources: frozen_sources(&request.occurrence.definition, &Cancellation::new()).unwrap(),
            sss_auto: None,
        };
        let spec = RunSpec {
            attempt_id: mode.into(),
            library: library.clone(),
            expected_core_version: "6.23.3+patches.8".into(),
            resources: vec![],
            work_dir: attempt.join("execution"),
            callbacks: attempt.join("execution/callbacks.jsonl"),
            transport: planner_runtime::device::CoreTransport::mumu12(device_root.clone(), 4242),
            adb: adb.clone(),
            address: if mode == "production" {
                "production".into()
            } else {
                "fixture".into()
            },
            touch_mode: "MiniTouch".into(),
            client_type: "Official".into(),
            tasks: vec![],
            core: Default::default(),
            ocr: None,
            instance_options: BTreeMap::new(),
            execution_timeout_seconds: 10,
        };
        let mut prepared = assemble(
            &request,
            &attempt,
            environment,
            data,
            &spec,
            "p",
            &|| 2000,
            &Cancellation::new(),
        )
        .unwrap();
        if mode == "production" {
            use planner_execution::{
                request::ExecutorRequest,
                resources::{AdmittedPlan, ResourceLayout, materialize},
            };
            let old = prepared.binding.executor_request.take().unwrap();
            let mut plan = old.prepared.admitted.plan;
            plan.orundum = Some(planner_planning::daily::OrundumIntent {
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
            let frozen = AdmittedPlan::freeze(plan).unwrap();
            let materialized = materialize(
                &frozen,
                &attempt,
                "production-execution",
                &ResourceLayout {
                    core_library: library.clone(),
                    base_resource: attempt.join("shared/base/resource"),
                    navigation_root: attempt.join("shared/navigation"),
                    client_type: "Official".into(),
                },
            )
            .unwrap();
            let req = ExecutorRequest::new(&spec, materialized, Default::default()).unwrap();
            prepared.binding.spec = Some(req.spec.clone());
            prepared.binding.executor_request = Some(req);
        }
        let process = if mode == "nonzero" {
            use planner_execution::{
                BusinessResult, BusinessStatus, EvidenceRef, ExecutionOutcome, ExecutionStatus,
                LedgerEvent,
            };
            let request = prepared.binding.executor_request.as_ref().unwrap();
            let evidence = vec![EvidenceRef {
                log: request.spec.callbacks.to_string_lossy().into_owned(),
                line: 1,
                observed_at_ms: 2000,
            }];
            planner_execution::report::publish_outcome(
                &request.prepared.root,
                &ExecutionOutcome {
                    attempt_id: mode.into(),
                    status: ExecutionStatus::Disconnected,
                    businesses: vec![BusinessResult {
                        id: "task:0".into(),
                        status: BusinessStatus::Unknown,
                        reason: "fixture disconnected before completion".into(),
                        task_ids: vec![1],
                        evidence: evidence.clone(),
                        details: json!({}),
                    }],
                    ledger: vec![LedgerEvent::Processed {
                        business_id: "task:0".into(),
                        operator: "fixture".into(),
                        item_id: "3003".into(),
                        quantity: 1,
                        evidence,
                    }],
                    callback_logs: vec![],
                    interrupted_businesses: vec![],
                    reason: None,
                },
            )
            .unwrap();
            let event = planner_runtime::worker::Event::Result {
                report: planner_runtime::core::RunReport {
                    attempt_id: mode.into(),
                    outcome: planner_runtime::core::TransportOutcome::CoreError,
                    task_ids: vec![1],
                    callbacks: request.spec.callbacks.clone(),
                    callback_count: 0,
                    enhanced_screenshot: true,
                },
            };
            let literal =
                serde_json::to_string(&(serde_json::to_string(&event).unwrap() + "\n")).unwrap();
            let code=r#"#include <windows.h>
#include <stdio.h>
int main(int argc,char**argv){FILE*f=fopen(argv[4],"ab");char line[1024];if(!f)return 3;fprintf(f,"{\"type\":\"identity\",\"pid\":%lu,\"attempt_id\":\"nonzero\"}\n",GetCurrentProcessId());fflush(f);if(!fgets(line,sizeof(line),stdin))return 4;fputs("{\"type\":\"ready\"}\n",f);fflush(f);if(!fgets(line,sizeof(line),stdin))return 5;fputs(RESULT_LITERAL,f);fflush(f);fclose(f);return 1;}
"#.replace("RESULT_LITERAL",&literal);
            compile_c(&attempt, "nonzero-worker", &code, false)
        } else {
            executor.clone()
        };
        let mut worker = ManagedExecutor::spawn(
            &process,
            prepared.binding.executor_request.as_ref().unwrap(),
            &attempt.join("worker"),
            attempt
                .join("daily-plan.json")
                .to_string_lossy()
                .into_owned(),
        )
        .unwrap();
        let began = Instant::now();
        loop {
            for event in worker.poll().unwrap() {
                if matches!(event, Event::Ready) {
                    worker.admit(true).unwrap();
                }
            }
            for signal in worker.daily_signals() {
                if let planner_daemon::daily::Signal::IntentStart {
                    query_id,
                    intent_id,
                    business_id,
                } = signal
                {
                    assert_eq!(mode, "production");
                    assert_eq!(intent_id, "intent");
                    assert_eq!(business_id, "task:0");
                    let trace = prepared
                        .binding
                        .executor_request
                        .as_ref()
                        .unwrap()
                        .prepared
                        .root
                        .join("core-fixture-trace.txt");
                    assert!(!fs::read_to_string(trace).unwrap().contains("append:"));
                    worker.intent_reply(&query_id, true).unwrap();
                }
            }
            if let Some(success) = worker.try_exit().unwrap() {
                assert_eq!(
                    success,
                    mode != "nonzero",
                    "known business failures use protocol Result with exit0"
                );
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(10));
        }
        let report = worker.business_report().unwrap();
        assert_eq!(report.recovery_required, mode == "nonzero");
        assert_eq!(report.orundum.is_some(), mode == "production");
        assert_eq!(report.tasks[0].retryable, mode == "failed");
        let outcome = report.outcome.unwrap();
        if mode == "nonzero" {
            assert_eq!(outcome.ledger.len(), 1);
        }
        assert!(!outcome.businesses[0].task_ids.is_empty());
        assert!(!outcome.businesses[0].evidence.is_empty());
        assert!(planner_runtime::worker::read_identity(&attempt.join("worker"), mode).is_ok());
        assert!(device.0.try_wait().unwrap().is_none());
        assert!(
            Path::new(&prepared.binding.executor_request.unwrap().prepared.root)
                .join("business-outcome.json")
                .is_file()
        );
    }
}

#[test]
fn pure_preparation_failure_freezes_report_without_core_or_worker() {
    use planner_daemon::production::{Environment, PlanningData, assemble};
    use planner_runtime::core::RunSpec;
    use std::{collections::BTreeMap, fs};
    let root = tempfile::tempdir().unwrap();
    planner_daemon::security::checked_directory(root.path()).unwrap();
    let config = account_scheme(root.path(), "tasks=['fight']");
    let request = planner_daemon::production::preview_request(
        &config,
        "p",
        &config.config.schedules[0].id,
        2000,
        &Default::default(),
        root.path(),
    )
    .unwrap();
    let activity = planner_planning::activity::ActivityData {
        side_stories: vec![],
        resource_collection: None,
        mini_games: vec![],
    };
    let environment = Environment {
        pins: vec![],
        snapshots_root: root.path().join("snapshots"),
        cache: root.path().join("cache"),
        library: root.path().join("never-loaded.dll"),
        core_version: "6.1.2".into(),
        base_resource: root.path().join("not-needed-resource"),
        navigation_root: root.path().join("not-needed-nav"),
        activity: activity.clone(),
    };
    let data = PlanningData {
        graph_assets: Default::default(),
        switch_account_name: None,
        source_issues: vec![],
        account: None,
        catalog: None,
        activity,
        copilot: Default::default(),
        navigation: BTreeMap::new(),
        asset_pins: vec![],
        sources: Default::default(),
        sss_auto: None,
    };
    let spec = RunSpec {
        attempt_id: "preview".into(),
        library: environment.library.clone(),
        expected_core_version: "6.1.2".into(),
        resources: vec![],
        work_dir: root.path().join("execution"),
        callbacks: root.path().join("execution/callbacks.jsonl"),
        transport: planner_runtime::device::CoreTransport::mumu12(
            root.path().join("no-mumu"),
            4242,
        ),
        adb: root.path().join("no-adb"),
        address: "fixture".into(),
        touch_mode: "MiniTouch".into(),
        client_type: "Official".into(),
        tasks: vec![],
        core: Default::default(),
        ocr: None,
        instance_options: BTreeMap::new(),
        execution_timeout_seconds: 10,
    };
    let prepared = assemble(
        &request,
        root.path(),
        environment,
        data,
        &spec,
        "p",
        &|| 2000,
        &Cancellation::new(),
    )
    .unwrap();
    assert!(prepared.binding.spec.is_none());
    assert!(prepared.binding.executor_request.is_none());
    let report = prepared.initial_report.unwrap();
    assert!(!report.recovery_required);
    assert!(
        report.tasks.iter().any(
            |task| task.status == planner_daemon::daily::BusinessState::Failed && task.retryable
        )
    );
    assert!(!root.path().join("execution").exists());
    assert!(!root.path().join("worker").exists());
    let frozen: planner_execution::resources::AdmittedPlan =
        serde_json::from_slice(&fs::read(root.path().join("daily-plan.json")).unwrap()).unwrap();
    frozen.verify().unwrap();
}

#[test]
fn stopped_instance_and_running_but_not_ready_have_distinct_preparation_states() {
    use planner_runtime::{
        mumu::{MuMu, SessionProbe},
        process::{Invocation, Output, ProcessRunner},
    };
    struct Runner(bool);
    impl ProcessRunner for Runner {
        fn run(&self, _: &Invocation) -> planner_runtime::Result<Output> {
            Ok(Output {
                stdout: json!({"1":{"name":"p","is_process_started":self.0}})
                    .to_string()
                    .into_bytes(),
                stderr: vec![],
            })
        }
    }
    struct Sessions;
    impl SessionProbe for Sessions {
        fn check(&self, _: &std::path::Path, _: u32) -> planner_runtime::Result<()> {
            Ok(())
        }
    }
    for running in [false, true] {
        let mumu = MuMu {
            root: "C:\\fixture".into(),
            runner: Runner(running),
            sessions: Sessions,
        };
        let instance = mumu.instances().unwrap().remove(0);
        let error = mumu
            .wait_ready(
                &instance,
                &Cancellation::new(),
                std::time::Duration::ZERO,
                std::time::Duration::ZERO,
            )
            .unwrap_err();
        assert_eq!(
            planner_daemon::production::failure_kind(&error, false),
            if running {
                planner_daemon::daily::FailureKind::Preparation
            } else {
                planner_daemon::daily::FailureKind::NotRunning
            }
        );
    }
    assert_eq!(
        planner_daemon::production::failure_kind(
            &planner_runtime::Error::Invalid("missing executable".into()),
            false
        ),
        planner_daemon::daily::FailureKind::Preparation
    );
}

fn item_table() -> Value {
    json!({"items":{"30073":{"name":"扭转醇"},"30083":{"name":"轻锰矿"},"30093":{"name":"研磨石"},"30103":{"name":"RMA70-12"},"31033":{"name":"晶体元件"},"31053":{"name":"化合切削液"}}})
}

struct PreparationHttp {
    urls: Mutex<Vec<String>>,
    malformed_shop: bool,
    cancelled: bool,
}
impl Client for PreparationHttp {
    fn send(&self, request: &Request) -> planner_runtime::Result<Response> {
        self.urls.lock().unwrap().push(request.url.clone());
        let mut catalog: Value = serde_json::from_str(include_str!(
            "../../planner-planning/tests/fixtures/clearance-catalog.json"
        ))
        .unwrap();
        catalog["item_table"] = item_table();
        catalog["activity_table"]["missionData"] = if self.malformed_shop {
            json!({"broken":true})
        } else {
            json!([{"id":"m1","missionGroup":"event","description":"累计消耗100理智"}])
        };
        let body = if request.url.contains("/git/ref/heads/master") {
            json!({"object":{"type":"commit","sha":"a".repeat(40)}})
        } else if request
            .url
            .starts_with("https://raw.githubusercontent.com/")
        {
            let name = request
                .url
                .rsplit('/')
                .next()
                .unwrap()
                .trim_end_matches(".json");
            catalog.get(name).cloned().unwrap_or_else(|| json!({}))
        } else {
            return Err(if self.cancelled {
                planner_runtime::Error::Cancelled
            } else {
                planner_runtime::Error::Runtime("optional source unavailable".into())
            });
        };
        Ok(Response {
            status: 200,
            url: request.url.clone(),
            headers: Default::default(),
            body: serde_json::to_vec(&body).unwrap(),
        })
    }
}
struct ObservationSource<'a> {
    clock: &'a std::sync::atomic::AtomicI64,
    advance: i64,
    calls: AtomicUsize,
}
impl planner_daemon::account::Source for ObservationSource<'_> {
    fn fetch(
        &self,
        _: &planner_core::config::Snapshot,
        profile: &str,
        _now: i64,
        _: &Cancellation,
    ) -> planner_daemon::account::Result<planner_daemon::account::Observation> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let completed = self.clock.fetch_add(self.advance, Ordering::SeqCst) + self.advance;
        let mut observed = observation(completed);
        observed.profile = profile.into();
        observed.fetched_at = completed;
        observed.info.cultivate = json!({"items":[],"characters":[]});
        observed.info.player_info["charInfoMap"] = json!({});
        Ok(observed)
    }
}
fn source_environment(root: &std::path::Path) -> planner_daemon::production::Environment {
    use planner_planning::activity::*;
    planner_daemon::production::Environment {
        pins: vec![],
        snapshots_root: root.join("snapshots"),
        cache: root.join("cache"),
        library: root.join("unused.dll"),
        core_version: "6.1.2".into(),
        base_resource: root.join("base"),
        navigation_root: root.join("navigation"),
        activity: ActivityData {
            side_stories: vec![SideStory {
                key: "SS".into(),
                name: "测试活动".into(),
                tip: "".into(),
                window: ActivityWindow {
                    starts_at: 1000,
                    ends_at: 3000,
                    timezone_offset: 8,
                },
                stages: vec![RecommendedStage {
                    display: "材料".into(),
                    value: "EV-EX-1".into(),
                    drop: "30012".into(),
                }],
                minimum_required: None,
            }],
            resource_collection: None,
            mini_games: vec![],
        },
    }
}
fn public_inputs(
    env: &planner_daemon::production::Environment,
    http: &dyn Client,
) -> planner_daemon::Result<planner_daemon::production::public::Inputs> {
    planner_daemon::production::public::Cache::default().inputs(
        env,
        http,
        &planner_assets::NativeExporter,
        2000,
        &Cancellation::new(),
        &|_, _| {},
    )
}
fn source_request(
    root: &std::path::Path,
) -> (
    planner_core::config::Snapshot,
    planner_daemon::daily::DailyRequest,
) {
    write_base_plan(root);
    let config = account_scheme(
        root,
        "tasks=['fight','rewards','infrast']\n[schemes.infrast]\nfile='fixed.json'\nplan_index=0",
    );
    let mut request = planner_daemon::production::preview_request(
        &config,
        "p",
        &config.config.schedules[0].id,
        2000,
        &Default::default(),
        root,
    )
    .unwrap();
    // Isolate failures of optional sources from the fixed business tasks.
    request.occurrence.definition.schedule.tasks[0] =
        serde_json::from_value(json!({"type":"Fight","params":{"stage":"1-7"}})).unwrap();
    (config, request)
}

#[test]
fn graph_overrides_are_validated_before_sources_are_loaded() {
    let root = tempfile::tempdir().unwrap();
    let (mut config, request) = source_request(root.path());
    let overrides = root.path().join("graph-overrides");
    fs::create_dir(&overrides).unwrap();
    fs::write(overrides.join("rewards.json"), r#"{"Received":{}}"#).unwrap();
    config.config.maa_core.graph_overrides = Some(overrides);
    let clock = std::sync::atomic::AtomicI64::new(2000);
    let account = ObservationSource {
        clock: &clock,
        advance: 0,
        calls: AtomicUsize::new(0),
    };
    let client = PreparationHttp {
        urls: Mutex::new(vec![]),
        malformed_shop: false,
        cancelled: false,
    };
    let environment = source_environment(root.path());
    let error = planner_daemon::production::load_data(
        &config,
        &request,
        &environment,
        &account,
        &client,
        &Default::default(),
        &|| 2000,
        &Cancellation::new(),
    )
    .err()
    .expect("missing nodes reject the whole preparation");
    let message = error.to_string();
    assert!(
        message.contains("rewards.json") && message.contains("missing required node"),
        "{message}"
    );
    assert_eq!(account.calls.load(Ordering::SeqCst), 0);
    assert!(client.urls.lock().unwrap().is_empty());
}

#[test]
fn explicit_clearance_prefetches_single_scripts_and_reuses_confirmed_retry_progress() {
    use planner_daemon::production::{compose, load_data};
    let document = json!({"stage_name":"act_02","difficulty":3,"opers":[],"actions":[]});
    let entry =
        json!({"id":123,"uploader_id":"7661","available":true,"content":document.to_string()});
    struct Routed {
        replies: Mutex<std::collections::VecDeque<Value>>,
        jobs: Mutex<Vec<String>>,
        catalog: PreparationHttp,
    }
    impl Client for Routed {
        fn send(&self, request: &Request) -> planner_runtime::Result<Response> {
            if let Some(path) = request.url.strip_prefix("https://prts.maa.plus") {
                self.jobs.lock().unwrap().push(path.into());
                let body = self
                    .replies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected job request");
                Ok(Response {
                    status: 200,
                    url: request.url.clone(),
                    headers: Default::default(),
                    body: serde_json::to_vec(&json!({"status_code":200,"data":body})).unwrap(),
                })
            } else {
                let mut response = self.catalog.send(request)?;
                if request.url.ends_with("/stage_table.json") {
                    let mut stages: Value = serde_json::from_slice(&response.body).unwrap();
                    stages["stages"]["act_02"]["code"] = json!("EV-2");
                    stages["stages"]["act_02#f#"]["code"] = json!("EV-2");
                    response.body = serde_json::to_vec(&stages).unwrap();
                }
                Ok(response)
            }
        }
    }
    let http = Routed {
        replies: Mutex::new(
            [
                json!({"data":[],"has_next":false}),
                json!({"data":[entry],"has_next":false}),
                entry,
            ]
            .into(),
        ),
        jobs: Mutex::new(vec![]),
        catalog: PreparationHttp {
            urls: Mutex::new(vec![]),
            malformed_shop: false,
            cancelled: false,
        },
    };
    let root = tempfile::tempdir().unwrap();
    let (config, mut request) = source_request(root.path());
    request.occurrence.definition.schedule.tasks =
        vec![toml::from_str("type='Clearance'").unwrap()];
    let first = [("act_01".into(), false), ("act_01".into(), true)];
    request
        .occurrence
        .cleared_this_run
        .insert("event".into(), first.clone().into());
    let clock = std::sync::atomic::AtomicI64::new(2000);
    let account = ObservationSource {
        clock: &clock,
        advance: 0,
        calls: AtomicUsize::new(0),
    };
    let env = source_environment(root.path());
    let data = load_data(
        &config,
        &request,
        &env,
        &account,
        &http,
        &public_inputs(&env, &http).unwrap(),
        &|| 2000,
        &Cancellation::new(),
    )
    .unwrap();
    let plan = compose(&request, &data, &env.cache, 2000, None).unwrap();
    let phase = plan.clearance.as_ref().unwrap_or_else(|| {
        panic!(
            "clearance missing: {:?}; source issues: {:?}; requests: {:?}",
            plan.diagnostics,
            data.source_issues,
            http.jobs.lock().unwrap().as_slice()
        )
    });
    assert!(first.iter().all(|key| phase.completed.contains(key)));
    assert_eq!(
        phase
            .targets
            .iter()
            .map(|t| t.target.script_id)
            .collect::<Vec<_>>(),
        [123, 123]
    );
    let seen = http.jobs.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0], "/set/query");
    assert!(seen[1].contains("levelKeyword=act_02&uploaderId=7661"));
    assert_eq!(seen[2], "/copilot/get/123");
}
#[test]
fn optional_copilot_navigation_and_shop_catalog_failures_keep_independent_award_and_base() {
    use planner_daemon::production::{SourceIssue, compose, load_data};
    for malformed_shop in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (config, mut request) = source_request(root.path());
        request
            .occurrence
            .definition
            .schedule
            .tasks
            .push(toml::from_str("type='Clearance'").unwrap());
        let clock = std::sync::atomic::AtomicI64::new(2000);
        let account = ObservationSource {
            clock: &clock,
            advance: 0,
            calls: AtomicUsize::new(0),
        };
        let http = PreparationHttp {
            urls: Mutex::new(vec![]),
            malformed_shop,
            cancelled: false,
        };
        let environment = source_environment(root.path());
        let data = load_data(
            &config,
            &request,
            &environment,
            &account,
            &http,
            &public_inputs(&environment, &http).unwrap(),
            &|| clock.load(Ordering::SeqCst),
            &Cancellation::new(),
        )
        .unwrap();
        assert!(
            data.source_issues
                .iter()
                .any(|issue| matches!(issue, SourceIssue::Copilot { .. }))
        );
        assert!(
            data.source_issues
                .iter()
                .any(|issue| matches!(issue, SourceIssue::Navigation { .. }))
        );
        let plan = compose(
            &request,
            &data,
            &environment.cache,
            clock.load(Ordering::SeqCst),
            None,
        )
        .unwrap();
        assert!(
            plan.tasks
                .iter()
                .any(|task| task.business_id == "task:1" && task.task_type == "Award")
        );
        assert!(
            plan.tasks
                .iter()
                .any(|task| task.business_id == "task:2" && task.task_type == "Infrast")
        );
        assert!(plan.tasks.iter().any(|task| task.business_id == "task:0"));
        assert!(plan.tasks.iter().all(|task| task.business_id != "task:3"));
        assert!(plan.failures.iter().any(|failure| failure.id == "task:3"));

        assert!(
            !plan
                .failures
                .iter()
                .any(|failure| failure.id == "task:1" || failure.id == "task:2")
        );
        assert!(
            plan.diagnostics
                .iter()
                .any(|issue| issue.kind == "source:copilot" && issue.owners == ["task:3"])
        );
        assert!(
            plan.diagnostics
                .iter()
                .any(|issue| issue.kind == "source:navigation"
                    && issue.owners.iter().any(|owner| owner == "reward:event"))
        );
        assert!(
            plan.businesses
                .iter()
                .any(|business| business.id == "reward:event"
                    && matches!(
                        business.state,
                        planner_planning::daily::PreparedState::Failed { .. }
                    ))
        );
    }
}
#[test]
fn shared_fixed_base_recruit_and_award_use_native_startup_without_an_account_observation() {
    use planner_core::config::{Snapshot, workspace::Documents};
    use planner_daemon::production::{compose, load_data, preview_request};
    let root = tempfile::tempdir().unwrap();
    let profiles = root.path().join("profiles");
    std::fs::create_dir(&profiles).unwrap();
    std::fs::write(profiles.join("fixed.json"), r#"{"plans":[{"rooms":{}}]}"#).unwrap();
    let mut documents = Documents {
        daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
        accounts: [(
            "p".into(),
            r#"
name = "p"
enabled = true
emulator = "shared"
[infrast]
file = "fixed.json"
plan_index = 0
[[schemes]]
id = "daily"
tasks = ["infrast", "recruit", "rewards"]
"#
            .into(),
        )]
        .into(),
    };
    documents.accounts.insert(
        "peer".into(),
        "name='peer'\nenabled=true\nemulator='Shared'".into(),
    );
    fs::create_dir(root.path().join("auth")).unwrap();
    fs::write(
        root.path().join("auth/p.json"),
        br#"{"phone":"13800006789","password":"private-fixture-password"}"#,
    )
    .unwrap();
    let config = Snapshot::parse(
        &documents.encode().unwrap(),
        &root.path().join("config.toml"),
    )
    .unwrap();
    let request = preview_request(
        &config,
        "p",
        &config.config.schedules[0].id,
        2000,
        &Default::default(),
        root.path(),
    )
    .unwrap();
    let environment = source_environment(root.path());
    let clock = std::sync::atomic::AtomicI64::new(2000);
    let account = ObservationSource {
        clock: &clock,
        advance: 0,
        calls: AtomicUsize::new(0),
    };
    let http = PreparationHttp {
        urls: Mutex::new(vec![]),
        malformed_shop: false,
        cancelled: false,
    };
    let data = load_data(
        &config,
        &request,
        &environment,
        &account,
        &http,
        &Default::default(),
        &|| 2000,
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(account.calls.load(Ordering::SeqCst), 0);
    let plan = compose(&request, &data, &environment.cache, 2000, None).unwrap();
    assert_eq!(
        plan.tasks
            .iter()
            .map(|task| task.task_type.as_str())
            .collect::<Vec<_>>(),
        ["StartUp", "Infrast", "Recruit", "Award", "CloseDown"]
    );
    assert_eq!(plan.tasks[0].params["account_name"], "138****6789");
    let frozen = serde_json::to_string(&plan).unwrap();
    assert!(!frozen.contains("13800006789"));
    assert!(!frozen.contains("private-fixture-password"));
}

#[test]
fn award_only_retry_does_not_request_completed_fight_or_new_activity_sources() {
    use planner_planning::daily::*;
    let root = tempfile::tempdir().unwrap();
    let (config, mut request) = source_request(root.path());
    request.occurrence.retry_number = 1;
    request.occurrence.selected_ids = vec!["task:1".into()];
    request.occurrence.business_manifest = [(0, "Fight"), (1, "Award"), (2, "Infrast")]
        .into_iter()
        .map(|(index, kind)| AdmittedBusiness {
            id: format!("task:{index}"),
            kind: BusinessKind::Configured {
                task_index: index,
                task_type: kind.into(),
            },
            scope: BusinessScope::Occurrence,
            state: PreparedState::Ready,
            dependencies: vec![],
        })
        .collect();
    request.occurrence.activity_scope = Some(vec![PreparationActivityScope {
        key: "SS".into(),
        name: "测试活动".into(),
        available_from: 1000,
        available_until: 3000,
        activity_ids: vec!["event".into()],
    }]);
    let clock = std::sync::atomic::AtomicI64::new(2000);
    let account = ObservationSource {
        clock: &clock,
        advance: 0,
        calls: AtomicUsize::new(0),
    };
    let http = PreparationHttp {
        urls: Mutex::new(vec![]),
        malformed_shop: false,
        cancelled: false,
    };
    let environment = source_environment(root.path());
    let data = planner_daemon::production::load_data(
        &config,
        &request,
        &environment,
        &account,
        &http,
        &Default::default(),
        &|| 2000,
        &Cancellation::new(),
    )
    .unwrap();
    assert!(http.urls.lock().unwrap().is_empty());
    assert_eq!(account.calls.load(Ordering::SeqCst), 0);
    assert!(data.account.is_none());
    assert!(data.catalog.is_none());
    assert!(data.activity.side_stories.is_empty());
    let pending = request.occurrence.selected_ids.iter().cloned().collect();
    let plan = planner_daemon::production::compose(
        &request,
        &data,
        &environment.cache,
        2000,
        Some(&pending),
    )
    .unwrap();
    let configured: Vec<_> = plan
        .businesses
        .iter()
        .filter(|business| matches!(business.kind, BusinessKind::Configured { .. }))
        .map(|business| business.id.as_str())
        .collect();
    assert_eq!(configured, ["task:1"]);
    assert!(plan.tasks.iter().all(|task| {
        task.business_id == "task:1"
            || plan.businesses.iter().any(|business| {
                business.id == task.business_id
                    && matches!(business.kind, BusinessKind::Lifecycle { .. })
            })
    }));
    assert!(plan.diagnostics.is_empty());
}
#[test]
fn slow_observation_uses_completed_clock_and_typed_optional_cancellation_propagates() {
    let root = tempfile::tempdir().unwrap();
    let (config, request) = source_request(root.path());
    let clock = std::sync::atomic::AtomicI64::new(2000);
    let account = ObservationSource {
        clock: &clock,
        advance: 301,
        calls: AtomicUsize::new(0),
    };
    let http = PreparationHttp {
        urls: Mutex::new(vec![]),
        malformed_shop: false,
        cancelled: false,
    };
    let environment = source_environment(root.path());
    let data = planner_daemon::production::load_data(
        &config,
        &request,
        &environment,
        &account,
        &http,
        &public_inputs(&environment, &http).unwrap(),
        &|| clock.load(Ordering::SeqCst),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(data.account.as_ref().unwrap().fetched_at, 2301);
    assert!(
        planner_daemon::production::compose(
            &request,
            &data,
            &environment.cache,
            clock.load(Ordering::SeqCst),
            None
        )
        .is_ok()
    );
    let cancelled = PreparationHttp {
        urls: Mutex::new(vec![]),
        malformed_shop: false,
        cancelled: true,
    };
    assert!(public_inputs(&environment, &cancelled).is_err());
}

#[test]
fn assembly_replans_at_completed_clock_after_optional_source_phase() {
    use planner_daemon::production::{PlanningData, assemble};
    use std::collections::BTreeMap;
    let root = tempfile::tempdir().unwrap();
    planner_daemon::security::checked_directory(root.path()).unwrap();
    let saturday = chrono::DateTime::parse_from_rfc3339("2026-11-14T12:00:00+08:00")
        .unwrap()
        .timestamp();
    let config = account_scheme(root.path(), "tasks=['rewards']");
    let mut request = planner_daemon::production::preview_request(
        &config,
        "p",
        &config.config.schedules[0].id,
        saturday,
        &Default::default(),
        root.path(),
    )
    .unwrap();
    request.occurrence.definition.schedule.tasks[0].enabled = false;
    let mut environment = source_environment(root.path());
    environment.activity.side_stories.clear();
    let data = PlanningData {
        graph_assets: Default::default(),
        switch_account_name: None,
        source_issues: vec![],
        account: None,
        catalog: None,
        activity: environment.activity.clone(),
        copilot: Default::default(),
        navigation: BTreeMap::new(),
        asset_pins: vec![],
        sources: Default::default(),
        sss_auto: None,
    };
    let spec = planner_runtime::core::RunSpec {
        attempt_id: "preview".into(),
        library: environment.library.clone(),
        expected_core_version: "6.1.2".into(),
        resources: vec![],
        work_dir: root.path().join("execution"),
        callbacks: root.path().join("execution/callbacks.jsonl"),
        transport: planner_runtime::device::CoreTransport::mumu12(root.path().join("not-used"), 1),
        adb: root.path().join("not-used-adb"),
        address: "not-used".into(),
        touch_mode: "MiniTouch".into(),
        client_type: "Official".into(),
        tasks: vec![],
        core: Default::default(),
        ocr: None,
        instance_options: BTreeMap::new(),
        execution_timeout_seconds: 10,
    };
    let clock_calls = AtomicUsize::new(0);
    let clock = || {
        if clock_calls.fetch_add(1, Ordering::SeqCst) == 0 {
            saturday
        } else {
            saturday + 86400
        }
    };
    let prepared = assemble(
        &request,
        root.path(),
        environment,
        data,
        &spec,
        "p",
        &clock,
        &Cancellation::new(),
    )
    .unwrap();
    assert!(prepared.binding.spec.is_none());
    assert!(prepared.binding.executor_request.is_none());
    let report = prepared.initial_report.unwrap();
    assert!(report.tasks.is_empty());
    assert!(prepared.binding.business_manifest.is_empty());
    assert!(clock_calls.load(Ordering::SeqCst) >= 2);
}

#[test]
fn explicit_clearance_skips_closed_or_completed_activity_without_copilot_requests() {
    use planner_daemon::production::{compose, load_data};
    use planner_planning::daily::PreparedState;

    for active in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let config = account_scheme(root.path(), "tasks=['clearance']");
        let mut request = planner_daemon::production::preview_request(
            &config,
            "p",
            &config.config.schedules[0].id,
            2000,
            &Default::default(),
            root.path(),
        )
        .unwrap();
        let mut environment = source_environment(root.path());
        if active {
            let catalog = serde_json::from_str(include_str!(
                "../../planner-planning/tests/fixtures/clearance-catalog.json"
            ))
            .unwrap();
            let scope =
                planner_planning::catalog::activity_scope(&catalog, "event", Some(2000)).unwrap();
            request
                .facts
                .completed
                .insert("event".into(), scope.required.into_iter().collect());
        } else {
            environment.activity.side_stories.clear();
        }
        let clock = std::sync::atomic::AtomicI64::new(2000);
        let account = ObservationSource {
            clock: &clock,
            advance: 0,
            calls: AtomicUsize::new(0),
        };
        let http = PreparationHttp {
            urls: Mutex::new(vec![]),
            malformed_shop: false,
            cancelled: false,
        };
        let public = public_inputs(&environment, &http).unwrap();
        http.urls.lock().unwrap().clear();
        let data = load_data(
            &config,
            &request,
            &environment,
            &account,
            &http,
            &public,
            &|| 2000,
            &Cancellation::new(),
        )
        .unwrap();
        let plan = compose(&request, &data, &environment.cache, 2000, None).unwrap();
        assert!(http.urls.lock().unwrap().is_empty());
        assert!(plan.tasks.is_empty());
        assert!(plan.failures.is_empty());
        assert!(plan.clearance.is_none());
        let [business] = plan.businesses.as_slice() else {
            panic!("expected independent clearance");
        };
        let PreparedState::Skipped { reason } = &business.state else {
            panic!("unexpected clearance state: {:?}", business.state);
        };
        assert!(reason.contains(if active { "已完成" } else { "没有开放" }));
        if !active {
            assert_eq!(account.calls.load(Ordering::SeqCst), 0);
        }
    }
}

#[test]
fn fight_stays_independent_and_skips_copilot_even_with_unfinished_stages() {
    struct NoCopilotHttp(PreparationHttp);
    impl Client for NoCopilotHttp {
        fn send(&self, request: &Request) -> planner_runtime::Result<Response> {
            if request.url.starts_with("https://prts.maa.plus/") {
                panic!("Fight contacted the copilot site");
            }
            self.0.send(request)
        }
    }
    let root = tempfile::tempdir().unwrap();
    let (config, request) = source_request(root.path());
    let environment = source_environment(root.path());
    let clock = std::sync::atomic::AtomicI64::new(2000);
    let account = ObservationSource {
        clock: &clock,
        advance: 0,
        calls: AtomicUsize::new(0),
    };
    let http = NoCopilotHttp(PreparationHttp {
        urls: Mutex::new(vec![]),
        malformed_shop: false,
        cancelled: false,
    });
    let data = planner_daemon::production::load_data(
        &config,
        &request,
        &environment,
        &account,
        &http,
        &public_inputs(&environment, &http).unwrap(),
        &|| 2000,
        &Cancellation::new(),
    )
    .unwrap();
    assert!(!data.source_issues.iter().any(|issue| matches!(
        issue,
        planner_daemon::production::SourceIssue::Copilot { .. }
    )));
    assert!(data.source_issues.iter().any(|issue| matches!(
        issue,
        planner_daemon::production::SourceIssue::Navigation {
            activity_id: Some(_),
            ..
        }
    )));
    let plan = planner_daemon::production::compose(&request, &data, &environment.cache, 2000, None)
        .unwrap();
    assert!(plan.clearance.is_none());
    assert!(
        !plan
            .attachments
            .keys()
            .any(|name| name.starts_with("clearance-"))
    );
    assert!(
        plan.tasks
            .iter()
            .any(|task| task.business_id == "task:0" && task.task_type == "Fight")
    );
    assert!(
        plan.tasks
            .iter()
            .any(|task| task.business_id == "task:1" && task.task_type == "Award")
    );
    assert!(
        plan.tasks
            .iter()
            .any(|task| task.business_id == "task:2" && task.task_type == "Infrast")
    );
    assert!(!plan.failures.iter().any(|failure| failure.id == "task:0"));
    let phase = plan
        .shops
        .iter()
        .find(|phase| phase.plan.activity_id == "event")
        .unwrap();
    assert_eq!(phase.blocked_reason.as_deref(), Some("entry_missing"));
    let owner = &plan.tasks[phase.after_task].business_id;
    assert_eq!(owner, "task:0");
    let diagnostic = plan
        .diagnostics
        .iter()
        .find(|issue| issue.kind == "source:navigation")
        .unwrap();
    assert!(diagnostic.owners.contains(owner));
    assert!(diagnostic.owners.contains(&"reward:event".into()));
}

#[test]
fn compose_merges_skland_normal_progress_before_planning_and_retains_persistence_proof() {
    let root = tempfile::tempdir().unwrap();
    let (_, request) = source_request(root.path());
    let environment = source_environment(root.path());
    let fixture: Value = serde_json::from_str(include_str!(
        "../../planner-planning/tests/fixtures/tl-normal-progress.json"
    ))
    .unwrap();
    let mut game: planner_planning::catalog::GameCatalog = serde_json::from_str(include_str!(
        "../../planner-planning/tests/fixtures/clearance-catalog.json"
    ))
    .unwrap();
    game.stage_table["stages"] = fixture["stages"].clone();
    for stage in game.stage_table["stages"]
        .as_object_mut()
        .unwrap()
        .values_mut()
    {
        stage["hardStagedId"] = Value::Null;
        stage["levelId"] = json!("fixture");
        stage["isStoryOnly"] = json!(stage["code"].as_str().unwrap().contains("-ST-"));
    }
    game.activity_table["zoneToActivity"] = json!({"act55side_zone1":"event"});
    game.zone_table["zones"] = json!({"act55side_zone1":{"zoneNameSecond":"普通区"}});
    game.zone_table["zoneValidInfo"] = json!({"act55side_zone1":{"startTs":1000,"endTs":2999}});
    let mut account = observation(1900);
    account.info.cultivate = json!({"items":[],"characters":[]});
    account.info.player_info["charInfoMap"] = json!({});
    account.info.player_info["activity"] = json!([{"actId":"event","zones":[{"zoneId":"act55side_zone1","clearedStage":15,"totalStage":15}]}]);
    let data = planner_daemon::production::PlanningData {
        graph_assets: Default::default(),
        switch_account_name: None,
        source_issues: vec![],
        account: Some(account),
        catalog: Some(std::sync::Arc::new(planner_assets::catalog::Catalog {
            game,
            campaign_table: json!({}),
            building_data: json!({}),
            item_table: item_table(),
            hashes: Default::default(),
        })),
        activity: environment.activity,
        sources: Default::default(),
        copilot: Default::default(),
        navigation: Default::default(),
        asset_pins: vec![],
        sss_auto: None,
    };
    let plan = planner_daemon::production::compose(&request, &data, &environment.cache, 2000, None)
        .unwrap();
    assert_eq!(plan.normal_zone_completions.len(), 1);
    assert_eq!(plan.normal_zone_completions[0].stage_ids.len(), 15);
    assert!(plan.shop_contexts[0].missing.is_empty());
    assert_eq!(plan.shop_contexts[0].completed.len(), 15);
    assert!(request.facts.completed.is_empty()); // the input snapshot was not mutated
}

fn account_scheme(root: &std::path::Path, scheme: &str) -> planner_core::config::Snapshot {
    let documents = planner_core::config::workspace::Documents {
        daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
        accounts: [("p".into(), format!("name='p'\nenabled=true\n[fight]\nannihilation=false\n[[schemes]]\nid='daily'\n{scheme}\n"))].into(),
    };
    planner_core::config::Snapshot::parse(&documents.encode().unwrap(), &root.join("config.toml"))
        .unwrap()
}

fn write_base_plan(root: &std::path::Path) {
    let profiles = root.join("profiles");
    std::fs::create_dir(&profiles).unwrap();
    std::fs::write(profiles.join("fixed.json"), r#"{"plans":[{"rooms":{}}]}"#).unwrap();
}
