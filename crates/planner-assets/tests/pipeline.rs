use image::{DynamicImage, ImageFormat, RgbaImage};
use md5::{Digest, Md5};
use planner_assets::{
    catalog, index, navigation,
    prepare::{self, Exporter, Options},
    roi,
    selection::{self, Requirement},
};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::http::{Client, Request, Response};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
fn png(w: u32, h: u32, transparent: bool) -> Vec<u8> {
    let image = RgbaImage::from_fn(w, h, |x, y| {
        image::Rgba([
            (x * 19 % 256) as u8,
            (y * 29 % 256) as u8,
            ((x + y) * 17 % 256) as u8,
            if transparent && (x < 5 || y < 5) {
                0
            } else if transparent && x < 12 {
                180
            } else {
                255
            },
        ])
    });
    let mut out = Cursor::new(vec![]);
    DynamicImage::ImageRgba8(image)
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    out.into_inner()
}
fn zip(name: &str, bytes: &[u8]) -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
    z.start_file(name, zip::write::SimpleFileOptions::default())
        .unwrap();
    z.write_all(bytes).unwrap();
    z.finish().unwrap().into_inner()
}
struct Http {
    resources: Mutex<BTreeMap<String, Vec<u8>>>,
    requests: Mutex<Vec<String>>,
}
impl Http {
    fn new() -> Self {
        Self {
            resources: Mutex::new(BTreeMap::new()),
            requests: Mutex::new(vec![]),
        }
    }
    fn put(&self, url: &str, v: Value) {
        self.resources
            .lock()
            .unwrap()
            .insert(url.into(), serde_json::to_vec(&v).unwrap());
    }
}
impl Client for Http {
    fn send(&self, r: &Request) -> planner_runtime::Result<Response> {
        self.requests.lock().unwrap().push(r.url.clone());
        let body = self
            .resources
            .lock()
            .unwrap()
            .get(&r.url)
            .unwrap_or_else(|| panic!("unexpected fixture request {}", r.url))
            .clone();
        assert!(body.len() as u64 <= r.max_body);
        Ok(Response {
            status: 200,
            url: r.url.clone(),
            headers: BTreeMap::new(),
            body,
        })
    }
}
struct Export {
    calls: AtomicUsize,
    fail: bool,
    cancel: bool,
    entry_panel: &'static str,
}
impl Exporter for Export {
    fn prepare_tool(
        &self,
        _: &dyn Client,
        root: &Path,
        _: &Cancellation,
    ) -> planner_assets::Result<PathBuf> {
        Ok(root.join("fixture.dll"))
    }
    fn export(
        &self,
        _: &Path,
        input: &Path,
        output: &Path,
        _: &Path,
        _: Duration,
        _: u64,
        cancel: &Cancellation,
    ) -> planner_assets::Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            fs::read(input.join("activity/[uc]act1side.ab")).unwrap(),
            b"UnityFS fixture AB"
        );
        fs::create_dir_all(output)?;
        let root = output.join("dyn/activity/[uc]act1side/prefabs");
        for (folder, name, data) in [
            (self.entry_panel, "bg_shop.png", png(96, 48, true)),
            (self.entry_panel, "btn_mission_text.png", png(96, 48, true)),
            (
                "shop/title_shop_act1side",
                "img_bkg.png",
                png(256, 128, false),
            ),
        ] {
            let path = root.join(folder).join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, data)?;
        } // force AssetStudio's flatten rule only when exactly one file; actual folder contains companion metadata.
        for folder in [
            root.join(self.entry_panel),
            root.join("shop/title_shop_act1side"),
        ] {
            fs::write(folder.join("companion.txt"), b"fixture export metadata")?;
        }
        if self.cancel {
            cancel.cancel();
        }
        if self.fail {
            return Err(planner_assets::Error::Invalid(
                "fixture exporter failed".into(),
            ));
        }
        Ok(())
    }
}
fn setup() -> (Http, Options) {
    let h = Http::new();
    h.put("https://ak-conf.hypergryph.com/config/prod/official/network_config",json!({"content":json!({"funcVer":"1","configs":{"1":{"network":{"hv":"https://ak-conf.hypergryph.com/Android/version","hu":"https://ak.hycdn.cn/assets"}}}}).to_string()}));
    version(&h, "r1");
    let o = Options {
        activity_id: "act1side".into(),
        bundles: vec!["activity/[uc]act1side.ab".into()],
        resolve_dependencies: false,
        max_bundle_bytes: 1024 * 1024,
        max_output_bytes: 4 * 1024 * 1024,
        export_timeout_secs: 10,
    };
    (h, o)
}
fn version(h: &Http, res: &str) {
    h.put(
        "https://ak-conf.hypergryph.com/Android/version",
        json!({"clientVersion":"2.7.91","resVersion":res}),
    );
    let bytes = b"UnityFS fixture AB";
    let container = zip("activity/[uc]act1side.ab", bytes);
    h.put(&format!("https://ak.hycdn.cn/assets/Android/assets/{res}/hot_update_list.json"),json!({"versionId":res,"abInfos":[{"name":"activity/[uc]act1side.ab","totalSize":container.len(),"abSize":bytes.len(),"md5":hex::encode(Md5::digest(bytes))}]}));
    h.resources.lock().unwrap().insert(
        format!("https://ak.hycdn.cn/assets/Android/assets/{res}/activity_%5Buc%5Dact1side.dat"),
        container,
    );
}
fn export() -> Export {
    Export {
        calls: AtomicUsize::new(0),
        fail: false,
        cancel: false,
        entry_panel: "act1side_activity_stage",
    }
}
#[test]
fn production_pipeline_reuses_content_keeps_version_and_pin_safe() {
    let cache = tempfile::tempdir().unwrap();
    let (h, o) = setup();
    let e = export();
    let cancel = Cancellation::new();
    let first = planner_assets::prepare(&h, &e, cache.path(), &o, &cancel).unwrap();
    assert_eq!(first.prepared.status, "exported");
    assert_eq!(first.prepared.asset_count, 3);
    let id = first.prepared.identity.clone();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(cache.path().join("activity-assets/.cleanup.lock"))
        .unwrap();
    assert!(fs2::FileExt::try_lock_exclusive(&lock).is_err());
    let navigation = navigation::build(&first, "act1side").unwrap();
    assert!(!navigation.images.is_empty());
    assert!(navigation.entries["shop"].len() >= 3);
    for entry in &navigation.entries["shop"] {
        let decoded = image::load_from_memory(&navigation.images[&entry.template])
            .unwrap()
            .to_rgb8();
        let [x, y, _, _] = entry.rect_move;
        assert!(
            decoded
                .get_pixel(x as u32, y as u32)
                .0
                .iter()
                .any(|v| *v >= 8)
        );
    }
    // A semitransparent stroke survives in the button label only.
    for (role, retained) in [("missions", true), ("shop", false)] {
        let entry = &navigation.entries[role][0];
        let pixels = image::load_from_memory(&navigation.images[&entry.template])
            .unwrap()
            .to_rgb8();
        assert_eq!(pixels.get_pixel(8, 15).0.iter().any(|v| *v != 0), retained);
    }
    let second = planner_assets::prepare(&h, &e, cache.path(), &o, &cancel).unwrap();
    assert!(second.prepared.reused);
    assert_eq!(second.prepared.identity, id);
    drop(second);
    version(&h, "r2");
    let third = planner_assets::prepare(&h, &e, cache.path(), &o, &cancel).unwrap();
    assert_ne!(third.prepared.identity, id);
    assert_eq!(e.calls.load(Ordering::SeqCst), 1);
    assert_eq!(first.prepared.res_version, "r1");
    assert_eq!(third.prepared.res_version, "r2");
    assert_ne!(
        fs::read(first.prepared.snapshot.join("READY")).unwrap(),
        fs::read(third.prepared.snapshot.join("READY")).unwrap()
    );
}
#[test]
fn exporter_failure_and_cancellation_never_publish() {
    for cancel_run in [false, true] {
        let cache = tempfile::tempdir().unwrap();
        let (h, o) = setup();
        let e = Export {
            fail: !cancel_run,
            cancel: cancel_run,
            ..export()
        };
        let cancel = Cancellation::new();
        assert!(planner_assets::prepare(&h, &e, cache.path(), &o, &cancel).is_err());
        assert!(!cache.path().join("activity-assets/snapshots").exists());
        let jobs = cache.path().join("activity-assets/jobs");
        assert_eq!(
            fs::read_dir(jobs)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().is_dir())
                .count(),
            1
        );
    }
}
#[test]
fn corrupt_cached_png_and_tightened_budget_are_rejected() {
    let cache = tempfile::tempdir().unwrap();
    let (h, mut o) = setup();
    let e = export();
    let c = Cancellation::new();
    let first = planner_assets::prepare(&h, &e, cache.path(), &o, &c).unwrap();
    let path = first.prepared.snapshot.join(&first.manifest.assets[0].path);
    drop(first);
    o.max_output_bytes = 1;
    assert!(planner_assets::prepare(&h, &e, cache.path(), &o, &c).is_err());
    o.max_output_bytes = 4 * 1024 * 1024;
    fs::write(path, b"bad").unwrap();
    assert!(planner_assets::prepare(&h, &e, cache.path(), &o, &c).is_err());
}
#[test]
fn bad_md5_duplicate_inputs_and_version_mismatch_fail() {
    let cache = tempfile::tempdir().unwrap();
    let (h, mut o) = setup();
    let e = export();
    let c = Cancellation::new();
    o.bundles.push("ACTIVITY/[uc]ACT1SIDE.ab".into());
    assert!(planner_assets::prepare(&h, &e, cache.path(), &o, &c).is_err());
    o.bundles.pop();
    h.put(
        "https://ak.hycdn.cn/assets/Android/assets/r1/hot_update_list.json",
        json!({"versionId":"r0","abInfos":[]}),
    );
    assert!(planner_assets::prepare(&h, &e, cache.path(), &o, &c).is_err());
    assert_eq!(e.calls.load(Ordering::SeqCst), 0);
}
#[test]
fn roi_callbacks_require_page_and_absence_does_not_clear() {
    let cache = tempfile::tempdir().unwrap();
    let key = "a".repeat(64);
    let result = json!({"text":"键领取","rect":[1050,140,100,30]});
    let mut discovery = roi::Discovery::default();
    discovery.callback("MissionControls", &result);
    assert!(discovery.roi.is_none());
    discovery.callback("MissionReady", &json!({}));
    discovery.callback("Claim", &result);
    assert_eq!(discovery.roi, Some([1025, 125, 150, 60]));
    assert_eq!(
        roi::save(cache.path(), &key, "act1side", &discovery),
        roi::SaveOutcome::Saved
    );
    assert_eq!(roi::load(cache.path(), &key), discovery.roi);
    let no_claim = roi::Discovery {
        page_verified: true,
        roi: None,
    };
    assert_eq!(
        roi::save(cache.path(), &key, "act1side", &no_claim),
        roi::SaveOutcome::Unchanged
    );
    assert_eq!(roi::load(cache.path(), &key), discovery.roi);
    assert!(roi::load(cache.path(), &"b".repeat(64)).is_none());
    let bad = json!({"text":"键领取","rect":[1270,0,40,20]});
    discovery.callback("CachedClaim", &bad);
    assert_eq!(discovery.roi, Some([1025, 125, 150, 60]));
    let file = cache.path().join("blocked");
    fs::write(&file, b"x").unwrap();
    assert!(matches!(
        roi::save(&file, &key, "act1side", &discovery),
        roi::SaveOutcome::CacheError(_)
    ));
}
#[test]
fn minimal_package_inherits_core_tasks_and_never_overwrites() {
    let cache = tempfile::tempdir().unwrap();
    let (h, o) = setup();
    let e = export();
    let pin = planner_assets::prepare(&h, &e, cache.path(), &o, &Cancellation::new()).unwrap();
    let resources = cache.path().join("resource");
    fs::create_dir(&resources).unwrap();
    fs::create_dir(resources.join("tasks")).unwrap();
    fs::write(resources.join("tasks.json"), b"invalid ignored legacy").unwrap();
    fs::write(
        resources.join("tasks/official.json"),
        br#"{"Ocr":{"algorithm":"OcrDetect"},"Image":{"algorithm":"MatchTemplate"}}"#,
    )
    .unwrap();
    let id = pin.manifest.assets[0].id.clone();
    let reqs = [
        Requirement {
            task: "Event@Ocr".into(),
            assets: vec![id.clone()],
        },
        Requirement {
            task: "Event@Image".into(),
            assets: vec![id],
        },
    ];
    let output = cache.path().join("package");
    let value =
        selection::package(&pin, &[&resources], &reqs, "v6.22.0", 1024 * 1024, &output).unwrap();
    assert_eq!(value["requirements"].as_array().unwrap().len(), 1);
    assert_eq!(value["requirements"][0]["task"], "Event@Image");
    assert_eq!(value["assets"].as_array().unwrap().len(), 1);
    assert!(
        selection::package(&pin, &[&resources], &reqs, "v6.22.0", 1024 * 1024, &output).is_err()
    );
}
#[test]
fn directory_freezes_all_six_tables_and_refuses_corrupt_cache() {
    let cache = tempfile::tempdir().unwrap();
    let h = Http::new();
    let commit = "a".repeat(40);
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
    let c = Cancellation::new();
    let a = catalog::load_commit(&h, cache.path(), &commit, &c).unwrap();
    assert_eq!(a.hashes.len(), 6);
    catalog::load_commit(&h, cache.path(), &commit, &c).unwrap();
    assert_eq!(h.requests.lock().unwrap().len(), 6);
    let path = cache.path().join(format!("stage-catalog/{commit}.json"));
    let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["building_data"] = json!({"changed":true});
    fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(catalog::load_commit(&h, cache.path(), &commit, &c).is_err());
}
#[test]
fn dependency_closure_handles_cycles_and_missing_targets() {
    let g = BTreeMap::from([
        ("a".into(), vec!["b".into()]),
        ("b".into(), vec!["a".into()]),
    ]);
    assert_eq!(index::closure(&g, &["a".into()]).unwrap(), ["a", "b"]);
    assert!(index::closure(&g, &["missing".into()]).is_err());
    for bytes in [vec![], vec![0; 160], vec![255; 1024]] {
        assert!(index::parse(&bytes).is_err());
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

struct RangeHttp {
    base: Http,
    apk: Vec<u8>,
    requests: AtomicUsize,
    wrong_status: bool,
    change_validator: bool,
}
impl Client for RangeHttp {
    fn send(&self, r: &Request) -> planner_runtime::Result<Response> {
        if r.url == "https://ak.hypergryph.com/downloads/android_lastest" {
            assert!(r.headers_only);
            return Ok(Response {
                status: 200,
                url: "https://ak.hycdn.cn/game.apk".into(),
                headers: BTreeMap::new(),
                body: vec![],
            });
        }
        if r.url != "https://ak.hycdn.cn/game.apk" {
            return self.base.send(r);
        }
        let previous_requests = self.requests.fetch_add(1, Ordering::SeqCst);
        let range = r.headers.get("Range").expect("APK must use bounded Range");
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
        assert!(b - a < 1024 * 1024);
        Ok(Response {
            status: if self.wrong_status { 200 } else { 206 },
            url: r.url.clone(),
            headers: BTreeMap::from([
                (
                    "Content-Range".into(),
                    format!("bytes {a}-{b}/{}", self.apk.len()),
                ),
                (
                    "ETag".into(),
                    if previous_requests > 0 && self.change_validator {
                        "changed"
                    } else {
                        "fixed"
                    }
                    .into(),
                ),
            ]),
            body: self.apk[a..=b].to_vec(),
        })
    }
}
fn base_apk() -> Vec<u8> {
    let mut z = zip::ZipWriter::new(Cursor::new(vec![]));
    let o =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    z.start_file("AndroidManifest.xml", o).unwrap();
    z.write_all(&manifest(&planner_runtime::apk::ApkInfo {
        package: "com.hypergryph.arknights".into(),
        version_code: 1,
        version_name: "2.7.91".into(),
    }))
    .unwrap();
    z.start_file("assets/AB/Android/activity/[uc]act1side.ab", o)
        .unwrap();
    z.write_all(b"UnityFS fixture AB").unwrap();
    z.start_file("unselected-large.bin", o).unwrap();
    z.write_all(&vec![42; 6 * 1024 * 1024]).unwrap();
    // The header of this unrelated member is outside both the manifest read and the suffix.
    z.start_file("unused-late.bin", o).unwrap();
    z.write_all(&vec![0; 768 * 1024]).unwrap();
    z.finish().unwrap().into_inner()
}
#[test]
fn selected_apk_member_is_read_by_pinned_ranges_without_full_download() {
    for (wrong, changed) in [(false, false), (true, false), (false, true)] {
        let cache = tempfile::tempdir().unwrap();
        let (h, o) = setup();
        h.put(
            "https://ak.hycdn.cn/assets/Android/assets/r1/hot_update_list.json",
            json!({"versionId":"r1","abInfos":[]}),
        );
        let h = RangeHttp {
            base: h,
            apk: base_apk(),
            requests: AtomicUsize::new(0),
            wrong_status: wrong,
            change_validator: changed,
        };
        let result = planner_assets::prepare(&h, &export(), cache.path(), &o, &Cancellation::new());
        if wrong || changed {
            assert!(result.is_err());
        } else {
            let pin = result.unwrap();
            assert_eq!(
                pin.manifest.source["inputs"][0]["provenance"]["source"],
                "apk_range"
            );
            assert_eq!(h.requests.load(Ordering::SeqCst), 2);
        }
    }
}
struct PinnedTool;
impl Exporter for PinnedTool {
    fn export(
        &self,
        _: &Path,
        _: &Path,
        _: &Path,
        _: &Path,
        _: Duration,
        _: u64,
        _: &Cancellation,
    ) -> planner_assets::Result<()> {
        panic!("invalid fixed tool must never execute")
    }
}
#[test]
fn native_exporter_missing_bundle_does_not_download_even_with_remote_metadata() {
    let cache = tempfile::tempdir().unwrap();
    let (h, o) = setup();
    h.resources.lock().unwrap().insert(
        prepare::EXPORTER_URL.into(),
        zip("ArknightsStudioCLI.dll", b"untrusted executable"),
    );
    let error = planner_assets::prepare(&h, &PinnedTool, cache.path(), &o, &Cancellation::new())
        .err()
        .unwrap();
    assert!(error.to_string().contains("bundled"));
    assert!(!cache.path().join("activity-assets/snapshots").exists());
}

#[cfg(windows)]
#[test]
fn native_export_process_enforces_exit_deadline_cancel_and_output_budget() {
    use std::process::Command;
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("host.c");
    let exe = root.path().join("host.exe");
    fs::write(&source,r#"#include <windows.h>
#include <stdio.h>
#include <string.h>
int main(int argc,char**argv){
 if(strstr(argv[1],"fail"))return 42;
 if(strstr(argv[1],"slow")){Sleep(30000);return 0;}
 char path[4096];snprintf(path,sizeof(path),"%s\\image.png",argv[argc-1]);FILE*f=fopen(path,"wb");if(!f)return 43;for(int i=0;i<10000;i++)fputc('x',f);fclose(f);return 0;
}"#).unwrap();
    let status = Command::new("cl.exe")
        .arg("/nologo")
        .arg(&source)
        .arg(format!("/Fe:{}", exe.display()))
        .arg(format!("/Fo:{}", root.path().join("host.obj").display()))
        .status()
        .unwrap();
    assert!(status.success());
    for mode in ["ok", "fail", "slow", "cancel", "budget"] {
        let job = root.path().join(mode);
        fs::create_dir(&job).unwrap();
        let cancel = Cancellation::new();
        let input = job.join("input");
        fs::create_dir(&input).unwrap();
        let output = job.join("output");
        let dll = if matches!(mode, "cancel" | "slow") {
            Path::new("slow.dll")
        } else if mode == "fail" {
            Path::new("fail.dll")
        } else {
            Path::new("ok.dll")
        };
        std::thread::scope(|scope| {
            if mode == "cancel" {
                let cancel = &cancel;
                scope.spawn(move || {
                    std::thread::sleep(Duration::from_millis(80));
                    cancel.cancel();
                });
            }
            let start = std::time::Instant::now();
            let result = prepare::export_process(
                &exe,
                dll,
                &input,
                &output,
                &job,
                Duration::from_millis(250),
                if mode == "budget" { 1 } else { 100000 },
                &cancel,
            );
            assert_eq!(result.is_ok(), mode == "ok", "{mode}: {result:?}");
            assert!(start.elapsed() < Duration::from_secs(5));
        });
    }
}

fn index_fixture(records: &[(&str, Vec<u32>)]) -> Vec<u8> {
    fn u16v(d: &mut Vec<u8>, v: u16) {
        d.extend(v.to_le_bytes());
    }
    fn u32v(d: &mut Vec<u8>, v: u32) {
        d.extend(v.to_le_bytes());
    }
    fn patch(d: &mut [u8], p: usize, v: usize) {
        d[p..p + 4].copy_from_slice(&(v as u32).to_le_bytes());
    }
    let mut data = vec![0; 128];
    u32v(&mut data, 16);
    data.extend([0, 0]);
    for v in [10, 12, 0, 4, 8] {
        u16v(&mut data, v);
    }
    let root = data.len();
    for v in [10, 8, 0] {
        u32v(&mut data, v);
    }
    let vector = data.len();
    u32v(&mut data, records.len() as u32);
    data.resize(data.len() + 4 * records.len(), 0);
    for (i, (name, dependencies)) in records.iter().enumerate() {
        for v in [12, 16, 4, 0, 8, 12] {
            u16v(&mut data, v);
        }
        let table = data.len();
        for v in [12, 0, 0, 4] {
            u32v(&mut data, v);
        }
        u32v(&mut data, dependencies.len() as u32);
        for dependency in dependencies {
            u32v(&mut data, *dependency);
        }
        let string = data.len();
        u32v(&mut data, name.len() as u32);
        data.extend(name.as_bytes());
        data.push(0);
        while !data.len().is_multiple_of(4) {
            data.push(0);
        }
        let field = vector + 4 + i * 4;
        patch(&mut data, field, table - field);
        patch(&mut data, table + 4, string - table - 4);
    }
    let field = root + 8;
    let end = data.len();
    patch(&mut data, field, end - field);
    data.extend([0; 4]);
    data
}
#[test]
fn official_dependency_index_drives_real_selected_inputs() {
    let cache = tempfile::tempdir().unwrap();
    let (h, mut o) = setup();
    o.resolve_dependencies = true;
    let index = index_fixture(&[
        ("activity/[uc]act1side.ab", vec![1]),
        ("shared/base.ab", vec![]),
    ]);
    assert_eq!(
        index::parse(&index).unwrap()["activity/[uc]act1side.ab"],
        ["shared/base.ab"]
    );
    let base = "https://ak.hycdn.cn/assets/Android/assets/r1/";
    let mut manifest: Value = serde_json::from_slice(
        &h.resources.lock().unwrap()[&format!("{base}hot_update_list.json")],
    )
    .unwrap();
    for (name, data, url) in [
        ("res.idx", index, "res.dat"),
        (
            "shared/base.ab",
            b"UnityFS dependency".to_vec(),
            "shared_base.dat",
        ),
    ] {
        let container = zip(name, &data);
        manifest["abInfos"].as_array_mut().unwrap().push(json!({"name":name,"totalSize":container.len(),"abSize":data.len(),"md5":hex::encode(Md5::digest(&data))}));
        h.resources
            .lock()
            .unwrap()
            .insert(format!("{base}{url}"), container);
    }
    h.put(&format!("{base}hot_update_list.json"), manifest);
    let pin =
        planner_assets::prepare(&h, &export(), cache.path(), &o, &Cancellation::new()).unwrap();
    assert_eq!(pin.prepared.dependency_scope, "index_closure");
    assert_eq!(pin.manifest.source["inputs"].as_array().unwrap().len(), 2);
    assert_eq!(pin.manifest.source["index"]["name"], "res.idx");
    o.bundles = vec!["activity/[uc]act1sre.ab".into()];
    let alias = planner_assets::prepare::prepare_with_alternate(
        &h,
        &export(),
        cache.path(),
        &o,
        Some("activity/[uc]act1side.ab"),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(
        alias.manifest.source["requested_bundles"],
        json!(["activity/[uc]act1side.ab"])
    );
    let bad = index_fixture(&[("a", vec![2])]);
    assert!(index::parse(&bad).is_err());
    let aliases = index_fixture(&[("a", vec![]), ("A", vec![])]);
    assert!(index::parse(&aliases).is_err());
}

#[test]
fn activity_root_resolves_versioned_bundle_before_shared_ui_fallback() {
    let cache = tempfile::tempdir().unwrap();
    let (h, mut options) = setup();
    options.resolve_dependencies = true;
    let logical = "activity/[uc]act1sre.ab";
    let suffixed = "activity/[uc]act1sre.44d806.ab";
    let alternate = "activity/[uc]act1side.ab";
    options.bundles = vec![logical.into()];
    let assets_base = "https://ak.hycdn.cn/assets/Android/assets/r1/";
    let manifest_url = format!("{assets_base}hot_update_list.json");
    let mut manifest: Value =
        serde_json::from_slice(&h.resources.lock().unwrap()[&manifest_url]).unwrap();
    let index = index_fixture(&[(suffixed, vec![1]), (alternate, vec![])]);
    for (name, leaf, bytes) in [
        ("res.idx", "res.dat", index.as_slice()),
        (
            suffixed,
            "activity_%5Buc%5Dact1sre.44d806.dat",
            b"UnityFS versioned",
        ),
    ] {
        let container = zip(name, bytes);
        manifest["abInfos"].as_array_mut().unwrap().push(json!({
            "name":name, "totalSize":container.len(), "abSize":bytes.len(),
            "md5":hex::encode(Md5::digest(bytes)),
        }));
        h.resources
            .lock()
            .unwrap()
            .insert(format!("{assets_base}{leaf}"), container);
    }
    h.put(&manifest_url, manifest);
    let exporter = Export {
        entry_panel: "panel_act1side_entry",
        ..export()
    };
    let pin = prepare::prepare_with_alternate(
        &h,
        &exporter,
        cache.path(),
        &options,
        Some(alternate),
        &Cancellation::new(),
    )
    .unwrap();
    assert_eq!(pin.manifest.source["requested_bundles"], json!([logical]));
    let inputs = pin.manifest.source["inputs"].as_array().unwrap();
    assert_eq!(
        inputs.iter().map(|v| &v["name"]).collect::<Vec<_>>(),
        [suffixed, alternate]
    );
    let assets = navigation::build(&pin, "act1side").unwrap();
    assert_eq!(assets.entries["shop"].len(), 4);
    assert_eq!(assets.entries["missions"].len(), 4);
}

#[test]
fn selected_members_get_their_own_transfer_budget_once() {
    use std::io::{Read, Seek, SeekFrom};
    let h = RangeHttp {
        base: Http::new(),
        apk: base_apk(),
        requests: AtomicUsize::new(0),
        wrong_status: false,
        change_validator: false,
    };
    let cancel = Cancellation::new();
    let mut reader = planner_runtime::apk::RangeReader::open(
        &h,
        "https://ak.hycdn.cn/game.apk",
        "ak.hycdn.cn",
        &cancel,
    )
    .unwrap();
    reader.seek(SeekFrom::Start(2 * 1024 * 1024)).unwrap();
    reader.read_exact(&mut vec![0; 1024 * 1024]).unwrap();
    reader.seek(SeekFrom::Start(4 * 1024 * 1024)).unwrap();
    reader.read_exact(&mut vec![0; 1024 * 1024]).unwrap();
    reader
        .allow_selected_members(1024 * 1024, 100, Duration::from_secs(3))
        .unwrap();
    reader.seek(SeekFrom::Start(1024 * 1024)).unwrap();
    let mut out = vec![0; 1024 * 1024];
    reader.read_exact(&mut out).unwrap();
    assert!(out.iter().all(|v| *v == 42));
    reader.seek(SeekFrom::Start(3 * 1024 * 1024)).unwrap();
    assert!(reader.read_exact(&mut [0]).is_err());
    assert!(
        reader
            .allow_selected_members(1, 100, Duration::from_secs(3))
            .is_err()
    );
}
