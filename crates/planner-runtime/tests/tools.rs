#![cfg(windows)]
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    Error, Result,
    apk::{self, ApkInfo},
    cache::{self, Policy, Protection},
    game_update::{self, Comparison, LatestApk, UnitStatus, UpdatePlan},
    http::{Client, Request, Response},
    mumu::{MuMu, SessionProbe},
    news::{self, Budget},
    process::{Invocation, Output, ProcessRunner},
    snapshots::{Kind, SnapshotStore},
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
    time::{Duration, SystemTime},
};
fn info(code: u64, name: &str) -> ApkInfo {
    ApkInfo {
        package: game_update::PACKAGE.into(),
        version_code: code,
        version_name: name.into(),
    }
}
fn manifest(info: &ApkInfo) -> Vec<u8> {
    manifest_with_launcher(info, None)
}
fn manifest_with_launcher(info: &ApkInfo, launcher: Option<&str>) -> Vec<u8> {
    fn u16v(out: &mut Vec<u8>, v: u16) {
        out.extend(v.to_le_bytes());
    }
    fn u32v(out: &mut Vec<u8>, v: u32) {
        out.extend(v.to_le_bytes());
    }
    let mut strings = vec![
        "manifest",
        "package",
        "versionCode",
        "versionName",
        &info.package,
        &info.version_name,
    ];
    if let Some(version) = launcher {
        strings.extend(["meta-data", "name", "value", "hgUpdateVersion", version]);
    }
    let mut content = Vec::new();
    let mut offsets = Vec::new();
    for s in &strings {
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
    fn start(out: &mut Vec<u8>, tag: u32, attrs: &[(u32, u32, u8, u32)]) {
        u16v(out, 0x102);
        u16v(out, 16);
        u32v(out, 36 + attrs.len() as u32 * 20);
        u32v(out, 1);
        u32v(out, u32::MAX);
        u32v(out, u32::MAX);
        u32v(out, tag);
        for value in [20, 20, attrs.len() as u16, 0, 0, 0] {
            u16v(out, value);
        }
        for &(key, raw, kind, value) in attrs {
            u32v(out, u32::MAX);
            u32v(out, key);
            u32v(out, raw);
            u16v(out, 8);
            out.extend([0, kind]);
            u32v(out, value);
        }
    }
    let mut node = Vec::new();
    start(
        &mut node,
        0,
        &[
            (1, 4, 3, 4),
            (2, u32::MAX, 0x10, info.version_code as u32),
            (3, 5, 3, 5),
        ],
    );
    if launcher.is_some() {
        start(&mut node, 6, &[(7, 9, 3, 9), (8, 10, 3, 10)]);
    }
    let mut out = Vec::new();
    u16v(&mut out, 3);
    u16v(&mut out, 8);
    u32v(&mut out, (8 + pool.len() + node.len()) as u32);
    out.extend(pool);
    out.extend(node);
    out
}
fn apk_bytes(info: &ApkInfo) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("AndroidManifest.xml", options).unwrap();
    writer.write_all(&manifest(info)).unwrap();
    writer.start_file("large.bin", options).unwrap();
    writer.write_all(&vec![0; 1024 * 1024]).unwrap();
    writer.finish().unwrap().into_inner()
}
const URL: &str = "https://ak.hycdn.cn/fixture/game.apk";
struct ApkHttp {
    bytes: Vec<u8>,
    ranges: Mutex<Vec<String>>,
    download_requests: AtomicUsize,
    transferred: AtomicUsize,
    wrong_status: bool,
    change_validator: bool,
}
impl ApkHttp {
    fn new(info: &ApkInfo) -> Self {
        Self {
            bytes: apk_bytes(info),
            ranges: Mutex::new(Vec::new()),
            download_requests: AtomicUsize::new(0),
            transferred: AtomicUsize::new(0),
            wrong_status: false,
            change_validator: false,
        }
    }
}
impl Client for ApkHttp {
    fn send(&self, request: &Request) -> Result<Response> {
        if request.url == game_update::LATEST_URL {
            assert!(request.headers_only);
            return Ok(Response {
                status: 200,
                url: URL.into(),
                headers: BTreeMap::new(),
                body: vec![],
            });
        }
        assert_eq!(request.url, URL);
        if request.headers_only {
            return Ok(Response {
                status: 200,
                url: URL.into(),
                headers: BTreeMap::from([("Content-Length".into(), self.bytes.len().to_string())]),
                body: vec![],
            });
        }
        if let Some(range) = request.headers.get("Range") {
            assert_eq!(request.required_status, Some(206));
            assert!(request.exact_url && request.identity_encoding);
            let mut ranges = self.ranges.lock().unwrap();
            if !ranges.is_empty() {
                assert_eq!(
                    request.headers.get("If-Range").map(String::as_str),
                    Some("v1")
                );
            }
            ranges.push(range.clone());
            let (start, end) = range
                .strip_prefix("bytes=")
                .unwrap()
                .split_once('-')
                .unwrap();
            let n = end.parse::<usize>().unwrap();
            let (start, end) = if start.is_empty() {
                (self.bytes.len().saturating_sub(n), self.bytes.len() - 1)
            } else {
                (start.parse::<usize>().unwrap(), n.min(self.bytes.len() - 1))
            };
            self.transferred
                .fetch_add(end - start + 1, Ordering::SeqCst);
            return Ok(Response {
                status: if self.wrong_status { 200 } else { 206 },
                url: URL.into(),
                headers: BTreeMap::from([
                    (
                        "Content-Range".into(),
                        format!("bytes {start}-{end}/{}", self.bytes.len()),
                    ),
                    (
                        "ETag".into(),
                        if self.change_validator && ranges.len() > 1 {
                            "v2"
                        } else {
                            "v1"
                        }
                        .into(),
                    ),
                ]),
                body: self.bytes[start..=end].to_vec(),
            });
        }
        self.download_requests.fetch_add(1, Ordering::SeqCst);
        Ok(Response {
            status: 200,
            url: URL.into(),
            headers: BTreeMap::from([("Content-Length".into(), self.bytes.len().to_string())]),
            body: self.bytes.clone(),
        })
    }
}
#[test]
fn apk_manifest_and_remote_ranges_validate_versions_and_never_fallback() {
    let target = info(200, "2.7.81");
    let bytes = manifest(&target);
    assert_eq!(apk::read_manifest(&bytes).unwrap(), target);
    for n in 0..bytes.len() {
        assert!(apk::read_manifest(&bytes[..n]).is_err());
    }
    let http = ApkHttp::new(&target);
    assert_eq!(
        apk::read_remote_apk(&http, URL, game_update::APK_HOST, &Cancellation::new()).unwrap(),
        target
    );
    let ranges = http.ranges.lock().unwrap();
    assert_eq!(ranges[0], "bytes=-524288");
    assert_eq!(
        ranges.len(),
        2,
        "the complete directory was already in the suffix"
    );
    assert!(http.transferred.load(Ordering::SeqCst) < http.bytes.len());
    assert_eq!(http.download_requests.load(Ordering::SeqCst), 0);
    for change in [false, true] {
        let mut http = ApkHttp::new(&target);
        http.wrong_status = !change;
        http.change_validator = change;
        assert!(
            apk::read_remote_apk(&http, URL, game_update::APK_HOST, &Cancellation::new()).is_err()
        );
        assert_eq!(http.download_requests.load(Ordering::SeqCst), 0);
    }
    assert!(apk::validate_url("https://evil.invalid/game.apk", game_update::APK_HOST).is_err());
    assert_eq!(
        game_update::comparison(&info(200, "2.7.82"), &target).unwrap(),
        Comparison::Ahead
    );
    assert!(game_update::installed_info("not installed", game_update::PACKAGE).is_err());
}
#[test]
fn remote_apk_reads_manifest_with_a_large_central_directory() {
    let target = info(200, "2.7.81");
    for zip64 in [false, true] {
        let mut http = ApkHttp::new(&target);
        let mut zip = zip::ZipWriter::new_append(Cursor::new(http.bytes)).unwrap();
        if zip64 {
            zip.set_zip64_comment(Some("ZIP64 directory"));
        }
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        // A valid directory spanning more than sixteen 1 MiB Range requests.
        let prefix = "a".repeat(2048);
        for index in 0..8192 {
            zip.start_file(format!("assets/{prefix}/resource_{index}.ab"), options)
                .unwrap();
        }
        http.bytes = zip.finish().unwrap().into_inner();
        let archive = zip::ZipArchive::new(Cursor::new(&http.bytes)).unwrap();
        let directory = archive.central_directory_start();
        let tail = http.bytes.len() as u64 - 512 * 1024;
        assert!(tail - directory > 16 * 1024 * 1024);
        assert_eq!(
            apk::read_remote_apk(&http, URL, game_update::APK_HOST, &Cancellation::new()).unwrap(),
            target
        );
        let ranges = http.ranges.lock().unwrap();
        assert_eq!(ranges[0], "bytes=-524288");
        let mut offset = directory;
        let mut reads = ranges[1..].iter();
        while offset < tail {
            let end = (offset + 1024 * 1024).min(tail);
            assert_eq!(
                reads.next().unwrap(),
                &format!("bytes={offset}-{}", end - 1)
            );
            offset = end;
        }
        assert_eq!(
            reads.count(),
            1,
            "only the manifest should require another request"
        );
        assert_eq!(http.download_requests.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn remote_apk_rejects_a_directory_extending_past_the_trailer() {
    let mut http = ApkHttp::new(&info(200, "2.7.81"));
    let end = http.bytes.len() - 22;
    http.bytes[end + 12..end + 16].copy_from_slice(&(end as u32 + 1).to_le_bytes());
    let error =
        apk::read_remote_apk(&http, URL, game_update::APK_HOST, &Cancellation::new()).unwrap_err();
    assert!(error.to_string().contains("directory bounds"));
    assert_eq!(http.ranges.lock().unwrap().as_slice(), &["bytes=-524288"]);
    assert_eq!(http.download_requests.load(Ordering::SeqCst), 0);
}

struct Sessions;
impl SessionProbe for Sessions {
    fn check(&self, _: &Path, _: u32) -> Result<()> {
        Ok(())
    }
}
struct Adb {
    installed: Mutex<BTreeMap<String, bool>>,
    installs: AtomicUsize,
    mutations: AtomicUsize,
}
impl ProcessRunner for Adb {
    fn run(&self, request: &Invocation) -> Result<Output> {
        let args: Vec<_> = request
            .args
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        let stdout = if request.executable.file_name().unwrap() == "MuMuManager.exe" {
            assert_eq!(args, ["info", "-v", "all"]);
            serde_json::to_vec(&json!({"1":{"name":"one","is_process_started":true,"adb_host_ip":"127.0.0.1","adb_port":1001},"2":{"name":"two","is_process_started":true,"adb_host_ip":"127.0.0.1","adb_port":1002},"3":{"name":"closed","is_process_started":false,"adb_host_ip":"","adb_port":0}})).unwrap()
        } else if args[0] == "connect" {
            b"connected".to_vec()
        } else {
            assert_eq!(args[0], "-s");
            let address = &args[1];
            match args[2].as_str() {
                "install" => {
                    assert_eq!(args[3], "-r");
                    assert!(Path::new(&args[4]).is_file());
                    self.installs.fetch_add(1, Ordering::SeqCst);
                    self.mutations.fetch_add(1, Ordering::SeqCst);
                    self.installed.lock().unwrap().insert(address.clone(), true);
                    b"Success\r\n".to_vec()
                }
                "shell" if args[3] == "getprop" => b"1".to_vec(),
                "shell" if args[3] == "dumpsys" => {
                    let target = self
                        .installed
                        .lock()
                        .unwrap()
                        .get(address)
                        .copied()
                        .unwrap_or(false);
                    format!(
                        "versionCode={} minSdk=24\nversionName={}\n",
                        if target { 200 } else { 100 },
                        if target { "2.7.81" } else { "2.7.80" }
                    )
                    .into_bytes()
                }
                "shell" if args[3] == "am" => {
                    assert_eq!(&args[3..], ["am", "force-stop", game_update::PACKAGE]);
                    self.mutations.fetch_add(1, Ordering::SeqCst);
                    vec![]
                }
                _ => panic!("unexpected ADB {args:?}"),
            }
        };
        Ok(Output {
            stdout,
            stderr: vec![],
        })
    }
}
fn mumu(root: &Path) -> MuMu<Adb, Sessions> {
    fs::create_dir_all(root.join("nx_main")).unwrap();
    for name in ["MuMuManager.exe", "adb.exe"] {
        fs::write(root.join("nx_main").join(name), b"fixture").unwrap();
    }
    MuMu::discover(
        root.into(),
        Adb {
            installed: Mutex::new(BTreeMap::new()),
            installs: AtomicUsize::new(0),
            mutations: AtomicUsize::new(0),
        },
        Sessions,
    )
    .unwrap()
}
#[test]
fn game_update_downloads_once_reobserves_and_never_touches_closed_emulators() {
    let root = tempfile::tempdir().unwrap();
    let mumu = mumu(&root.path().join("mumu"));
    let http = ApkHttp::new(&info(200, "2.7.81"));
    let target = game_update::latest_apk(&http, &Cancellation::new(), 1000).unwrap();
    let plan = UpdatePlan {
        profiles: vec![
            ("a".into(), "one".into()),
            ("b".into(), "two".into()),
            ("c".into(), "closed".into()),
        ],
        install: true,
        exclusions: Default::default(),
        cache_directory: root.path().join("apk"),
    };
    let mut notices = Vec::new();
    let report = game_update::process(
        &mumu,
        &http,
        target.clone(),
        &plan,
        &Cancellation::new(),
        &mut |notice| {
            notices.push(notice.clone());
            Ok(())
        },
    )
    .unwrap();
    assert!(matches!(
        report.units[0].status,
        UnitStatus::UpdatedResourcesPending
    ));
    assert!(matches!(
        report.units[1].status,
        UnitStatus::UpdatedResourcesPending
    ));
    assert!(matches!(report.units[2].status, UnitStatus::NotRunning));
    assert_eq!(notices.len(), 2);
    assert_eq!(http.download_requests.load(Ordering::SeqCst), 1);
    assert_eq!(mumu.runner.installs.load(Ordering::SeqCst), 2);
    game_update::process(
        &mumu,
        &http,
        target,
        &plan,
        &Cancellation::new(),
        &mut |_| panic!("current APK must not reinstall"),
    )
    .unwrap();
    assert_eq!(http.download_requests.load(Ordering::SeqCst), 1);
}
#[test]
fn apk_update_falls_back_once_for_missing_or_mismatched_delta_source() {
    struct Device {
        inner: Adb,
        pulls: AtomicUsize,
    }
    impl ProcessRunner for Device {
        fn run(&self, request: &Invocation) -> Result<Output> {
            const BASE: &str = "/data/app/~~old==/com.hypergryph.arknights-abc==/base.apk";
            let args: Vec<_> = request
                .args
                .iter()
                .map(|arg| arg.to_str().unwrap())
                .collect();
            let stdout = match args.get(2..) {
                Some(["shell", "pm", "path", _]) => format!("package:{BASE}\r\n").into_bytes(),
                Some(["exec-out", "unzip", "-p", BASE, "AndroidManifest.xml"]) => {
                    manifest_with_launcher(&info(100, "2.7.80"), Some("77.0.0"))
                }
                Some(["shell", "stat", "-c", "%s", BASE]) => b"3".to_vec(),
                Some(["pull", BASE, path]) => {
                    self.pulls.fetch_add(1, Ordering::SeqCst);
                    fs::write(path, b"bad")?;
                    vec![]
                }
                Some(["shell", "dumpsys", "package", _]) => {
                    let mut output = self.inner.run(request)?;
                    let sign = ["a1"; 32].join(":");
                    output
                        .stdout
                        .extend_from_slice(format!("    Signatures: [{sign}]\n").as_bytes());
                    return Ok(output);
                }
                _ => return self.inner.run(request),
            };
            Ok(Output {
                stdout,
                stderr: vec![],
            })
        }
    }
    struct Official {
        apk: ApkHttp,
        has_patch: bool,
        queries: AtomicUsize,
    }
    impl Client for Official {
        fn send(&self, request: &Request) -> Result<Response> {
            if !request.url.starts_with("https://launcher.hypergryph.com/") {
                return self.apk.send(request);
            }
            assert!(request.url.contains("version=77.0.0&size=3&sign="));
            assert!(request.url.ends_with(&"A1".repeat(32)));
            self.queries.fetch_add(1, Ordering::SeqCst);
            let body = if self.has_patch {
                json!({"action":1,"update_type":1,"client_version":"2.7.81","update_info":{
                    "source_package":{"md5":"900150983cd24fb0d6963f7d28e17f72","package_size":"3"},
                    "patch":{"md5":"900150983cd24fb0d6963f7d28e17f72","package_size":"3","url":"https://ak.hycdn.cn/test/Android/patches/delta"},
                    "package":{"md5":"900150983cd24fb0d6963f7d28e17f72","package_size":self.apk.bytes.len().to_string(),"url":URL}
                }})
            } else {
                json!({"action":1,"update_type":0,"client_version":"2.7.81"})
            };
            Ok(Response {
                status: 200,
                url: request.url.clone(),
                headers: Default::default(),
                body: serde_json::to_vec(&body)?,
            })
        }
    }
    for has_patch in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let original = mumu(&root.path().join("mumu"));
        let mumu = MuMu::discover(
            original.root,
            Device {
                inner: original.runner,
                pulls: AtomicUsize::new(0),
            },
            Sessions,
        )
        .unwrap();
        let http = Official {
            apk: ApkHttp::new(&info(200, "2.7.81")),
            has_patch,
            queries: AtomicUsize::new(0),
        };
        let cancel = Cancellation::new();
        let target = game_update::latest_apk(&http, &cancel, 1000).unwrap();
        let result = game_update::process(
            &mumu,
            &http,
            target,
            &UpdatePlan {
                profiles: vec![("a".into(), "one".into()), ("b".into(), "two".into())],
                install: true,
                exclusions: Default::default(),
                cache_directory: root.path().join("cache"),
            },
            &cancel,
            &mut |_| Ok(()),
        )
        .unwrap();
        assert!(
            result
                .units
                .iter()
                .all(|unit| unit.status == UnitStatus::UpdatedResourcesPending)
        );
        assert_eq!(http.queries.load(Ordering::SeqCst), 1);
        assert_eq!(
            mumu.runner.pulls.load(Ordering::SeqCst),
            usize::from(has_patch)
        );
        assert_eq!(http.apk.download_requests.load(Ordering::SeqCst), 1);
    }
}
#[test]
fn apk_batch_updates_healthy_instance_and_reports_missing_aliased_and_isolated_targets() {
    let root = tempfile::tempdir().unwrap();
    let mumu = mumu(&root.path().join("mumu"));
    let http = ApkHttp::new(&info(200, "2.7.81"));
    let target = game_update::latest_apk(&http, &Cancellation::new(), 1000).unwrap();
    let cases = [
        (
            vec![
                ("good", "one"),
                ("missing", "no such instance"),
                ("a", "two"),
                ("b", "TWO"),
            ],
            None,
        ),
        (
            vec![
                ("good", "one"),
                ("missing", "no such instance"),
                ("renamed", "two"),
            ],
            Some(2),
        ),
    ];
    for (profiles, isolated) in cases {
        let plan = UpdatePlan {
            profiles: profiles
                .iter()
                .map(|(profile, name)| (profile.to_string(), name.to_string()))
                .collect(),
            install: true,
            exclusions: game_update::UpdateExclusions {
                indices: isolated.into_iter().collect(),
                ..Default::default()
            },
            cache_directory: root.path().join("apk"),
        };
        let report = game_update::process(
            &mumu,
            &http,
            target.clone(),
            &plan,
            &Cancellation::new(),
            &mut |notice| {
                assert_eq!(notice.profile, "good");
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(
            report
                .units
                .iter()
                .map(|unit| unit.profile.as_str())
                .collect::<Vec<_>>(),
            profiles
                .iter()
                .map(|(profile, _)| *profile)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            report.units[0].status,
            if isolated.is_some() {
                UnitStatus::UpToDate
            } else {
                UnitStatus::UpdatedResourcesPending
            }
        );
        assert!(
            report.units[1..]
                .iter()
                .all(|unit| unit.status == UnitStatus::Unavailable)
        );
        assert_eq!(report.units[1].index, None);
        if isolated.is_some() {
            assert_eq!(report.units[2].index, Some(2));
            assert!(
                report.units[2]
                    .reason
                    .as_ref()
                    .unwrap()
                    .contains("isolated")
            );
        }
    }
    assert_eq!(http.download_requests.load(Ordering::SeqCst), 1);
    assert_eq!(mumu.runner.installs.load(Ordering::SeqCst), 1);
}
#[test]
fn game_inspect_is_read_only_and_failed_install_fence_prevents_mutation() {
    let root = tempfile::tempdir().unwrap();
    let mumu = mumu(&root.path().join("mumu"));
    let http = ApkHttp::new(&info(200, "2.7.81"));
    let target = LatestApk {
        url: URL.into(),
        metadata: info(200, "2.7.81"),
        checked_at: 1000,
    };
    let mut plan = UpdatePlan {
        profiles: vec![("a".into(), "one".into())],
        install: false,
        exclusions: Default::default(),
        cache_directory: root.path().join("apk"),
    };
    let report = game_update::process(
        &mumu,
        &http,
        target.clone(),
        &plan,
        &Cancellation::new(),
        &mut |_| panic!("inspect fence"),
    )
    .unwrap();
    assert!(matches!(report.units[0].status, UnitStatus::UpdateRequired));
    assert_eq!(http.download_requests.load(Ordering::SeqCst), 0);
    assert_eq!(mumu.runner.mutations.load(Ordering::SeqCst), 0);
    plan.install = true;
    let report = game_update::process(
        &mumu,
        &http,
        target,
        &plan,
        &Cancellation::new(),
        &mut |_| Err(Error::Runtime("durable pending fence failed".into())),
    )
    .unwrap();
    assert!(matches!(report.units[0].status, UnitStatus::Error));
    assert_eq!(mumu.runner.mutations.load(Ordering::SeqCst), 0);
}
fn article(id: &str, revision: u32) -> Vec<u8> {
    let content = json!({"cid":id,"title":"公告","data":format!("<p>revision {revision}</p>"),"displayTime":123});
    let text = format!("1:[\"$\",\"client\",null,{{\"articleData\":{content}}}]");
    let half = text.len() / 2;
    let split = text.char_indices().find(|(i, _)| *i >= half).unwrap().0;
    [&text[..split], &text[split..]]
        .iter()
        .map(|s| format!("<script>self.__next_f.push({});</script>", json!([1, s])))
        .collect::<String>()
        .into_bytes()
}
struct NewsHttp {
    revision: AtomicUsize,
    fail: AtomicBool,
    requests: Mutex<Vec<Request>>,
    cancel_after: Option<usize>,
    cancel: Option<std::sync::Arc<Cancellation>>,
}
impl NewsHttp {
    fn new() -> Self {
        Self {
            revision: AtomicUsize::new(1),
            fail: AtomicBool::new(false),
            requests: Mutex::new(Vec::new()),
            cancel_after: None,
            cancel: None,
        }
    }
}
impl Client for NewsHttp {
    fn send(&self, request: &Request) -> Result<Response> {
        let mut requests = self.requests.lock().unwrap();
        requests.push(request.clone());
        if self.cancel_after == Some(requests.len()) {
            self.cancel.as_ref().unwrap().cancel();
        }
        if self.fail.load(Ordering::SeqCst) {
            return Ok(Response {
                status: 429,
                url: request.url.clone(),
                headers: BTreeMap::from([("Retry-After".into(), "120".into())]),
                body: vec![],
            });
        }
        let rev = self.revision.load(Ordering::SeqCst);
        let etag = format!("v{rev}");
        let (status, body) = if request.url.contains("/api/news") {
            (200,serde_json::to_vec(&json!({"code":0,"data":{"list":[{"cid":"1"},{"cid":"2"},{"cid":"3"}],"end":true}})).unwrap())
        } else if request.headers.get("If-None-Match") == Some(&etag) {
            (304, vec![])
        } else {
            (
                200,
                article(request.url.rsplit('/').next().unwrap(), rev as u32),
            )
        };
        Ok(Response {
            status,
            url: request.url.clone(),
            headers: BTreeMap::from([("ETag".into(), etag)]),
            body,
        })
    }
}
#[test]
fn news_flight_body_fair_paging_etag_revisions_and_persisted_backoff() {
    let root = tempfile::tempdir().unwrap();
    let http = NewsHttp::new();
    let budget = Budget {
        max_pages: 2,
        max_articles: 1,
        failure_backoff: 60,
    };
    let cancel = Cancellation::new();
    let mut ids = Vec::new();
    for now in [1000, 1001, 1002, 1003] {
        let report = news::collect(root.path(), &budget, &cancel, &http, &|| now).unwrap();
        ids.extend(report.articles.keys().cloned());
        assert!(!report.scan_complete);
    }
    assert_eq!(ids, ["1", "2", "3", "1"]);
    let report = news::collect(
        root.path(),
        &Budget {
            max_articles: 10,
            ..budget.clone()
        },
        &cancel,
        &http,
        &|| 1100,
    )
    .unwrap();
    assert!(report.scan_complete);
    assert!(report.changed_ids.is_empty());
    assert_eq!(report.articles["1"].fetched_at, Some(1000));
    assert_eq!(report.articles["1"].checked_at, Some(1100));
    http.revision.store(2, Ordering::SeqCst);
    let report = news::collect(
        root.path(),
        &Budget {
            max_articles: 10,
            ..budget.clone()
        },
        &cancel,
        &http,
        &|| 1200,
    )
    .unwrap();
    assert_eq!(report.changed_ids.len(), 3);
    assert_eq!(report.articles["1"].revisions.len(), 2);
    http.fail.store(true, Ordering::SeqCst);
    assert!(news::collect(root.path(), &budget, &cancel, &http, &|| 1300).is_err());
    let n = http.requests.lock().unwrap().len();
    assert!(news::collect(root.path(), &budget, &cancel, &http, &|| 1400).is_err());
    assert_eq!(http.requests.lock().unwrap().len(), n);
    let state: Value =
        serde_json::from_slice(&fs::read(root.path().join("official-news/index.json")).unwrap())
            .unwrap();
    assert_eq!(state["retry_at"], 1420);
    assert_eq!(
        state["articles"]["1"]["revisions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}
#[test]
fn news_cancellation_preserves_discovery_without_failure_backoff_and_shell_is_error() {
    assert!(news::parse_article(b"<html>navigation shell</html>", "1").is_err());
    assert!(
        Budget {
            max_pages: 0,
            max_articles: 1,
            failure_backoff: 60
        }
        .validate()
        .is_err()
    );
    let root = tempfile::tempdir().unwrap();
    let cancel = std::sync::Arc::new(Cancellation::new());
    let mut http = NewsHttp::new();
    http.cancel_after = Some(2);
    http.cancel = Some(cancel.clone());
    assert!(matches!(
        news::collect(
            root.path(),
            &Budget {
                max_pages: 2,
                max_articles: 3,
                failure_backoff: 60
            },
            &cancel,
            &http,
            &|| 1000
        ),
        Err(Error::Cancelled)
    ));
    let state: Value =
        serde_json::from_slice(&fs::read(root.path().join("official-news/index.json")).unwrap())
            .unwrap();
    assert_eq!(state["articles"].as_object().unwrap().len(), 3);
    assert_eq!(state["retry_at"], 0);
}
fn age(path: &Path) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(10 * 86400))
        .unwrap();
}
#[test]
fn cache_preserves_pins_protected_paths_news_and_unknown_layouts() {
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("cache");
    fs::create_dir_all(cache.join("downloads")).unwrap();
    fs::create_dir_all(cache.join("official-news")).unwrap();
    let old = cache.join("downloads").join("a".repeat(64));
    fs::write(&old, b"old").unwrap();
    age(&old);
    let protected = cache.join("downloads").join("b".repeat(64));
    fs::write(&protected, b"protected").unwrap();
    age(&protected);
    fs::write(cache.join("downloads/user-notes"), b"user").unwrap();
    fs::write(cache.join("official-news/index.json"), b"evidence").unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file"), b"resource").unwrap();
    let snapshots = root.path().join("snapshots");
    let store = SnapshotStore::new(&snapshots).unwrap();
    let pin = store.publish_tree(&source, Kind::Resource, None).unwrap();
    age(&pin.snapshot.directory.join("file"));
    age(&snapshots
        .join(".pins")
        .join(format!("{}.lock", pin.snapshot.id)));
    fs::write(source.join("file"), b"new resource").unwrap();
    let newest = store.publish_tree(&source, Kind::Resource, None).unwrap();
    let report = cache::clean(
        &cache,
        &[snapshots],
        &Policy::default(),
        &Protection {
            paths: vec![protected.clone()],
        },
        SystemTime::now() + Duration::from_secs(20 * 86400),
    )
    .unwrap();
    assert_eq!(report.removed_entries, 1);
    assert!(report.busy_entries >= 1);
    assert!(!old.exists());
    assert!(protected.exists());
    assert!(cache.join("downloads/user-notes").exists());
    assert!(cache.join("official-news/index.json").exists());
    assert!(pin.snapshot.directory.exists());
    assert!(newest.snapshot.directory.exists());
}

#[test]
fn cache_preserves_recovery_evidence_and_live_apk_operation_lock() {
    use fs2::FileExt;
    let root = tempfile::tempdir().unwrap();
    let cache = root.path().join("cache");
    let job = cache.join("activity-assets/jobs").join("a".repeat(32));
    fs::create_dir_all(&job).unwrap();
    fs::write(
        job.join("core-execution.json"),
        b"unreadable recovery evidence",
    )
    .unwrap();
    let apk = cache.join("apk");
    fs::create_dir_all(&apk).unwrap();
    let artifact = apk.join("latest.apk");
    fs::write(&artifact, b"in use").unwrap();
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(apk.join(".artifact.lock"))
        .unwrap();
    FileExt::lock_shared(&lock).unwrap();
    let report = cache::clean(
        &cache,
        &[],
        &Policy::default(),
        &Protection::default(),
        SystemTime::now() + Duration::from_secs(20 * 86400),
    )
    .unwrap();
    assert_eq!(report.removed_entries, 0);
    assert_eq!(report.busy_entries, 1);
    assert_eq!(report.protected_entries, 1);
    assert!(artifact.exists());
    assert!(job.exists());
}
#[test]
fn news_missing_or_corrupt_304_cache_fails_and_persists_backoff() {
    let root = tempfile::tempdir().unwrap();
    let http = NewsHttp::new();
    let budget = Budget {
        max_pages: 1,
        max_articles: 3,
        failure_backoff: 60,
    };
    let cancel = Cancellation::new();
    news::collect(root.path(), &budget, &cancel, &http, &|| 1000).unwrap();
    let index: Value =
        serde_json::from_slice(&fs::read(root.path().join("official-news/index.json")).unwrap())
            .unwrap();
    let key = format!("{}/news/1", news::ORIGIN);
    let hash = index["documents"][key]["sha256"].as_str().unwrap();
    fs::write(
        root.path()
            .join("official-news/responses")
            .join(format!("{hash}.bin")),
        b"corrupt",
    )
    .unwrap();
    assert!(news::collect(root.path(), &budget, &cancel, &http, &|| 1100).is_err());
}

#[test]
fn news_page_budget_and_repeated_nonterminal_page_do_not_claim_completion() {
    struct Pages;
    impl Client for Pages {
        fn send(&self, request: &Request) -> Result<Response> {
            let body = if request.url.contains("/api/") {
                serde_json::to_vec(&json!({"code":0,"data":{"list":[{"cid":"1"}],"end":false}}))
                    .unwrap()
            } else {
                article("1", 1)
            };
            Ok(Response {
                status: 200,
                url: request.url.clone(),
                headers: BTreeMap::new(),
                body,
            })
        }
    }
    let cancel = Cancellation::new();
    let root = tempfile::tempdir().unwrap();
    let report = news::collect(
        root.path(),
        &Budget {
            max_pages: 1,
            max_articles: 10,
            failure_backoff: 60,
        },
        &cancel,
        &Pages,
        &|| 1000,
    )
    .unwrap();
    assert!(!report.pagination_complete && !report.scan_complete);
    let root = tempfile::tempdir().unwrap();
    assert!(
        news::collect(
            root.path(),
            &Budget {
                max_pages: 2,
                max_articles: 10,
                failure_backoff: 60
            },
            &cancel,
            &Pages,
            &|| 1000
        )
        .is_err()
    );
}
#[test]
fn cache_keeps_the_newest_core_and_rejects_wrong_entry_shapes() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("file"), b"fake Core").unwrap();
    let snapshots = root.path().join("snapshots");
    let store = SnapshotStore::new(&snapshots).unwrap();
    let ids: Vec<_> = ["1.0.0", "3.0.0", "2.0.0"]
        .iter()
        .map(|version| {
            store
                .publish_tree(&source, Kind::Core, Some(version))
                .unwrap()
                .snapshot
                .id
                .clone()
        })
        .collect();
    let wrong = root.path().join("cache/downloads").join("a".repeat(64));
    fs::create_dir_all(&wrong).unwrap();
    fs::write(wrong.join("user-file"), b"must remain").unwrap();
    let report = cache::clean(
        &root.path().join("cache"),
        std::slice::from_ref(&snapshots),
        &Policy::default(),
        &Protection::default(),
        SystemTime::now() + Duration::from_secs(20 * 86400),
    )
    .unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.removed_entries, 2);
    assert!(!snapshots.join(&ids[0]).exists());
    assert!(snapshots.join(&ids[1]).exists());
    assert!(!snapshots.join(&ids[2]).exists());
    assert!(wrong.join("user-file").exists());
}

#[test]
fn changed_full_apk_metadata_is_not_installed_or_redownloaded_for_next_account() {
    let root = tempfile::tempdir().unwrap();
    let mumu = mumu(&root.path().join("mumu"));
    let http = ApkHttp::new(&info(200, "2.7.81"));
    let latest = LatestApk {
        url: URL.into(),
        metadata: info(201, "2.7.82"),
        checked_at: 1000,
    };
    let plan = UpdatePlan {
        profiles: vec![("a".into(), "one".into()), ("b".into(), "two".into())],
        install: true,
        exclusions: Default::default(),
        cache_directory: root.path().join("apk"),
    };
    let report = game_update::process(
        &mumu,
        &http,
        latest,
        &plan,
        &Cancellation::new(),
        &mut |_| panic!("invalid APK must not reach installation fence"),
    )
    .unwrap();
    assert!(
        report
            .units
            .iter()
            .all(|u| matches!(u.status, UnitStatus::Error))
    );
    assert_eq!(http.download_requests.load(Ordering::SeqCst), 1);
    assert_eq!(mumu.runner.mutations.load(Ordering::SeqCst), 0);
}

// The first instance has an uncertain remote install; the second still completes independently.
struct UncertainAdb {
    inner: Adb,
    failure: &'static str,
}
impl ProcessRunner for UncertainAdb {
    fn run(&self, request: &Invocation) -> Result<Output> {
        let args: Vec<_> = request.args.iter().map(|s| s.to_string_lossy()).collect();
        if args.get(1).is_some_and(|s| s == "127.0.0.1:1001")
            && args.get(2).is_some_and(|s| s == "install")
        {
            let output = self.inner.run(request)?;
            return match self.failure {
                "timeout" => Err(Error::Runtime("fixture timeout".into())),
                "utf8" => Ok(Output {
                    stdout: vec![255],
                    stderr: vec![],
                }),
                "unreadable" => Ok(output),
                "metadata" => {
                    self.inner
                        .installed
                        .lock()
                        .unwrap()
                        .insert("127.0.0.1:1001".into(), false);
                    Ok(output)
                }
                _ => unreachable!(),
            };
        }
        if self.failure == "unreadable"
            && args.get(1).is_some_and(|s| s == "127.0.0.1:1001")
            && args.get(3).is_some_and(|s| s == "dumpsys")
            && self.inner.installed.lock().unwrap().get("127.0.0.1:1001") == Some(&true)
        {
            return Ok(Output {
                stdout: b"metadata unavailable".to_vec(),
                stderr: vec![],
            });
        }
        self.inner.run(request)
    }
}
#[test]
fn invoked_install_uncertainty_survives_later_success() {
    for failure in ["timeout", "utf8", "metadata", "unreadable"] {
        let root = tempfile::tempdir().unwrap();
        let original = mumu(&root.path().join("mumu"));
        let mumu = MuMu::discover(
            original.root,
            UncertainAdb {
                inner: original.runner,
                failure,
            },
            Sessions,
        )
        .unwrap();
        let http = ApkHttp::new(&info(200, "2.7.81"));
        let report = game_update::process(
            &mumu,
            &http,
            LatestApk {
                url: URL.into(),
                metadata: info(200, "2.7.81"),
                checked_at: 1000,
            },
            &UpdatePlan {
                profiles: vec![("a".into(), "one".into()), ("b".into(), "two".into())],
                install: true,
                exclusions: Default::default(),
                cache_directory: root.path().join("apk"),
            },
            &Cancellation::new(),
            &mut |notice| {
                assert!(notice.instance.is_some());
                Ok(())
            },
        )
        .unwrap();
        assert!(
            matches!(report.units[0].status, UnitStatus::RecoveryRequired),
            "{failure}"
        );
        assert!(matches!(
            report.units[1].status,
            UnitStatus::UpdatedResourcesPending
        ));
        assert_eq!(mumu.runner.inner.installs.load(Ordering::SeqCst), 2);
    }
}
#[test]
fn explicit_install_recovery_requires_target_and_unchanged_running_identity_read_only() {
    let root = tempfile::tempdir().unwrap();
    let mumu = mumu(&root.path().join("mumu"));
    let expected = mumu.instances().unwrap().remove(0);
    let target = info(200, "2.7.81");
    assert!(game_update::verify_install_target(&mumu, &expected, &target).is_err());
    mumu.runner
        .installed
        .lock()
        .unwrap()
        .insert(expected.address.clone().unwrap(), true);
    assert_eq!(
        game_update::verify_install_target(&mumu, &expected, &target).unwrap(),
        target
    );
    let mut changed = expected.clone();
    changed.name = "renamed".into();
    assert!(game_update::verify_install_target(&mumu, &changed, &target).is_err());
    changed = expected.clone();
    changed.address = Some("127.0.0.1:1999".into());
    assert!(game_update::verify_install_target(&mumu, &changed, &target).is_err());
    let mut closed = mumu.instances().unwrap().remove(2);
    closed.running = true;
    closed.address = Some("127.0.0.1:1003".into());
    assert!(game_update::verify_install_target(&mumu, &closed, &target).is_err());
    assert_eq!(mumu.runner.mutations.load(Ordering::SeqCst), 0);
    assert_eq!(mumu.runner.installs.load(Ordering::SeqCst), 0);
}
