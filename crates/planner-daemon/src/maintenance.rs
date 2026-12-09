//! Explicit blocking maintenance. Actor admission, durable facts and emulator
//! ownership remain outside this module; native work runs on a preparation thread.
use crate::Result;
use planner_core::config::Snapshot;
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    apk::ApkInfo,
    cache::{self, Protection},
    core::{CallbackEvent, RunReport, RunSpec, Task, TransportOutcome},
    game_update::{self, InstallNotice, LatestApk, UnitStatus, UpdateExclusions, UpdatePlan},
    http::{Client, PublicClient, Request as HttpRequest},
    mumu::{self, MuMu, NativeSessions, SessionProbe},
    news,
    process::{NativeRunner, ProcessRunner, invocation},
    snapshots::{CoreProbe, Http, Pin, PublicHttp, SnapshotStore, WorkerProbe},
    worker::{Event, Worker},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
const VERSION_URL: &str = "https://raw.githubusercontent.com/MaaAssistantArknights/MaaResource/main/resource/version.json";
const ARCHIVE_URL: &str =
    "https://github.com/MaaAssistantArknights/MaaResource/archive/refs/heads/main.zip";
const ARCHIVE_PREFIX: &str = "MaaResource-main/resource";
const HOT_UPDATE: &str = "https://api.maa.plus/MaaAssistantArknights/api";
const READY_NODE: &str = "Planner@GameResources@Ready";
const CHECK_NODE: &str = "Planner@GameResources@Check";
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    GameInspect {
        #[serde(default)]
        profiles: Vec<String>,
    },
    GameUpdate,
    GameResources {
        profile: String,
        target: ApkInfo,
        instance_index: u32,
    },
    NewsCollect {
        budget: news::Budget,
    },
    ActivityFetch,
    AssetsPrepare {
        options: planner_assets::Options,
    },
    RuntimeEnsure,
    RuntimePrepare,
    ResourcePrepareAndCheck,
    ResourceUpdate,
    CacheClean,
}
impl Request {
    fn from_action_fields(method: &str) -> Option<&'static [&'static str]> {
        match method {
            "game.inspect" => Some(&["profiles"]),
            "news.collect" => Some(&["budget"]),
            "assets.prepare" => Some(&["options"]),
            _ => None,
        }
    }

    pub fn from_method(method: &str, params: Value) -> Result<Self> {
        let action = match method {
            "game.inspect" => "game_inspect",
            "news.collect" => "news_collect",
            "activity.fetch" => "activity_fetch",
            "assets.prepare" => "assets_prepare",
            "runtime.ensure" => "runtime_ensure",
            "runtime.prepare" => "runtime_prepare",
            "resource.prepare_and_check" => "resource_prepare_and_check",
            "resource.update" => "resource_update",
            "cache.clean" => "cache_clean",
            _ => return Err("unknown maintenance method".into()),
        };
        let mut params = params
            .as_object()
            .cloned()
            .ok_or("maintenance parameters must be object")?;
        let allowed: &[&str] = match self::Request::from_action_fields(method) {
            Some(v) => v,
            None => &[],
        };
        if params.keys().any(|key| !allowed.contains(&key.as_str())) {
            return Err("unknown maintenance parameter".into());
        }
        if params.contains_key("action") {
            return Err("maintenance action cannot be supplied in parameters".into());
        }
        params.insert("action".into(), json!(action));
        Ok(serde_json::from_value(Value::Object(params))?)
    }
    pub fn admission(&self, config: &Snapshot) -> Result<Admission> {
        let (targets, mutating, exclusive_resources) = match self {
            Self::GameInspect { profiles } => (profiles.as_slice(), false, false),
            Self::GameUpdate => ([].as_slice(), true, false),
            Self::GameResources { profile, .. } => (std::slice::from_ref(profile), true, false),
            Self::RuntimeEnsure
            | Self::RuntimePrepare
            | Self::ResourceUpdate
            | Self::CacheClean => ([].as_slice(), true, true),
            Self::ResourcePrepareAndCheck => (
                [].as_slice(),
                true,
                config.config.maa_core.resource_dir.is_none(),
            ),
            _ => ([].as_slice(), true, false),
        };
        let mut profiles = vec![];
        let mut emulator_names = vec![];
        if matches!(
            self,
            Self::GameInspect { .. } | Self::GameUpdate | Self::GameResources { .. }
        ) {
            let enabled = config
                .config
                .profiles
                .iter()
                .filter(|p| p.enabled)
                .collect::<Vec<_>>();
            if targets.is_empty() {
                for p in enabled {
                    profiles.push(p.name.clone());
                    emulator_names.push(mumu::name_key(p.emulator_name()));
                }
            } else {
                let mut seen = BTreeSet::new();
                for name in targets {
                    if !seen.insert(name) {
                        return Err("duplicate maintenance profile".into());
                    }
                    let profile = enabled
                        .iter()
                        .find(|p| p.name == *name)
                        .ok_or("maintenance profile is missing or disabled")?;
                    profiles.push(name.clone());
                    emulator_names.push(mumu::name_key(profile.emulator_name()));
                }
            }
            if profiles.is_empty() {
                return Err("game maintenance requires enabled profiles".into());
            }
            // APK inspection and installation are properties of the Android instance.
            // Keep one owner for its install journal and subsequent resource check.
            let mut devices = BTreeSet::new();
            (profiles, emulator_names) = profiles
                .into_iter()
                .zip(emulator_names)
                .filter(|(_, device)| devices.insert(device.clone()))
                .unzip();
        }
        match self {
            Self::NewsCollect { budget } => budget.validate()?,
            Self::AssetsPrepare { options } => options.validate()?,
            _ => (),
        }
        Ok(Admission {
            profiles,
            emulator_names,
            mutating,
            exclusive_resources,
            install_barrier_required: matches!(self, Self::GameUpdate),
        })
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Admission {
    pub profiles: Vec<String>,
    /// Canonical keys; every target is exclusively reserved, even for inspect.
    pub emulator_names: Vec<String>,
    pub mutating: bool,
    pub exclusive_resources: bool,
    pub install_barrier_required: bool,
}
#[derive(Debug, Clone)]
pub struct Context {
    pub operation_id: String,
    pub operation_root: PathBuf,
    pub workspace_dir: Option<PathBuf>,
    pub active_operation_ids: BTreeSet<String>,
    pub cache_directory: PathBuf,
    pub snapshot_roots: Vec<PathBuf>,
    pub protection_paths: Vec<PathBuf>,
    pub apk_exclusions: UpdateExclusions,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dependency {
    pub root: PathBuf,
    pub id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadinessNotice {
    pub operation_id: String,
    pub ordinal: u32,
    pub profile: String,
    pub target: ApkInfo,
    pub spec: RunSpec,
    pub dependencies: Vec<Dependency>,
    pub worker_root: PathBuf,
}
/// Actor-bound durable ACKs. Rejection prohibits the corresponding external action.
pub trait Barriers: Send + Sync {
    fn before_install(&self, notice: &InstallNotice) -> Result<()>;
    fn before_readiness(&self, notice: &ReadinessNotice) -> Result<()>;
    /// Called after Owned/Ready and before launching the game or admitting Core.
    fn before_worker_admission(&self, _notice: &ReadinessNotice) -> Result<()> {
        Err("durable worker identity admission unavailable".into())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evidence {
    pub callback_log: PathBuf,
    pub line: u64,
    pub observed_at_ms: u128,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ResourceStatus {
    NotRequested,
    Pending {
        reason: Option<String>,
    },
    Ready {
        target: ApkInfo,
        evidence: Vec<Evidence>,
        report: RunReport,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameUnit {
    pub apk: game_update::UnitReport,
    pub resources: ResourceStatus,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameReport {
    pub latest: LatestApk,
    pub units: Vec<GameUnit>,
    pub recovery_required: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameResourcesReport {
    pub profile: String,
    pub resources: ResourceStatus,
    pub recovery_required: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceCheck {
    pub current: String,
    pub latest: String,
    pub available: bool,
    pub directory: PathBuf,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeReport {
    pub dependencies: Vec<Dependency>,
    pub core_version: String,
    pub library: PathBuf,
    pub resources: Vec<PathBuf>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityReport {
    #[serde(default)]
    pub lifetimes: Vec<crate::activity_state::Lifetime>,
    pub source_sha256: String,
    pub data: planner_planning::activity::ActivityData,
    pub regions: Vec<planner_planning::catalog::ActivityRegions>,
    pub catalog_commit: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "report", rename_all = "snake_case")]
pub enum Response {
    Game(GameReport),
    GameResources(GameResourcesReport),
    News(news::Report),
    Activity(ActivityReport),
    Assets(planner_assets::Prepared),
    Runtime(RuntimeReport),
    Resource(ResourceCheck),
    Cache(cache::Report),
}
pub struct Outcome {
    pub response: Response,
    /// Actor must retain all pins until response/facts are durably consumed.
    pub pins: Vec<Pin>,
    pub asset_pins: Vec<planner_assets::SnapshotPin>,
}
impl Outcome {
    pub fn succeeded(&self) -> bool {
        match &self.response {
            Response::Game(report) => {
                !report.recovery_required
                    && report.units.iter().all(|unit| {
                        !matches!(
                            unit.apk.status,
                            UnitStatus::NotRunning
                                | UnitStatus::Unavailable
                                | UnitStatus::Cancelled
                                | UnitStatus::Error
                                | UnitStatus::RecoveryRequired
                        )
                    })
            }
            Response::GameResources(report) => {
                !report.recovery_required
                    && matches!(report.resources, ResourceStatus::Ready { .. })
            }
            Response::Cache(report) => report.errors.is_empty(),
            _ => true,
        }
    }
}
pub trait Backend: Send + Sync + 'static {
    fn execute(
        &self,
        request: &Request,
        config: &Snapshot,
        context: &Context,
        cancel: &Cancellation,
        barriers: &dyn Barriers,
    ) -> Result<Outcome>;
    fn execute_logged(
        &self,
        request: &Request,
        config: &Snapshot,
        context: &Context,
        cancel: &Cancellation,
        barriers: &dyn Barriers,
        _sink: &crate::logging::Sink<'_>,
    ) -> Result<Outcome> {
        self.execute(request, config, context, cancel, barriers)
    }
}
pub struct NativeBackend {
    pub executable: PathBuf,
}
pub struct Adapters<'a> {
    pub client: &'a dyn Client,
    pub archives: &'a dyn Http,
    pub probe: &'a dyn CoreProbe,
    pub exporter: &'a dyn planner_assets::Exporter,
    pub readiness: &'a dyn ReadinessRunner,
    pub now: &'a dyn Fn() -> i64,
}
/// Trusted process fixture seam; production uses the independently owned Worker.
pub trait ReadinessRunner: Send + Sync {
    fn run(
        &self,
        notice: &ReadinessNotice,
        cancel: &Cancellation,
        before_admit: &mut dyn FnMut() -> Result<()>,
    ) -> Result<ReadinessExit>;
}
pub struct ReadinessExit {
    pub report: Option<RunReport>,
    pub recovery_required: bool,
    pub reason: Option<String>,
}
pub struct NativeReadiness {
    pub executable: PathBuf,
}
impl Backend for NativeBackend {
    fn execute(
        &self,
        request: &Request,
        config: &Snapshot,
        context: &Context,
        cancel: &Cancellation,
        barriers: &dyn Barriers,
    ) -> Result<Outcome> {
        self.execute_logged(request, config, context, cancel, barriers, &|_| {})
    }
    fn execute_logged(
        &self,
        request: &Request,
        config: &Snapshot,
        context: &Context,
        cancel: &Cancellation,
        barriers: &dyn Barriers,
        sink: &crate::logging::Sink<'_>,
    ) -> Result<Outcome> {
        sink(crate::logging::record(
            "daemon",
            "info",
            "maintenance",
            "后台维护已开始。",
        ));
        let result = (|| {
            let client = PublicClient::new()?;
            let transport = PublicHttp::new()?;
            let archives = crate::logging::ProgressHttp {
                quiet_small: false,
                inner: &transport,
                sink,
            };
            let probe = WorkerProbe {
                executable: self.executable.clone(),
                runner: NativeRunner,
            };
            let readiness = NativeReadiness {
                executable: self.executable.clone(),
            };
            let clock = || chrono::Utc::now().timestamp();
            let adapters = Adapters {
                client: &client,
                archives: &archives,
                probe: &probe,
                exporter: &planner_assets::NativeExporter,
                readiness: &readiness,
                now: &clock,
            };
            let mumu = if matches!(
                request,
                Request::GameInspect { .. } | Request::GameUpdate | Request::GameResources { .. }
            ) {
                Some(MuMu::discover(
                    mumu::locate_root(config.config.mumu.path.as_deref())?,
                    NativeRunner,
                    NativeSessions,
                )?)
            } else {
                None
            };
            execute_with(
                request,
                config,
                context,
                cancel,
                barriers,
                mumu.as_ref(),
                &adapters,
            )
        })();
        if let Err(error) = &result {
            sink(crate::logging::record(
                "daemon",
                "error",
                "maintenance",
                crate::logging::safe_failure(error.as_ref()),
            ));
        }
        result
    }
}
fn cancelled(cancel: &Cancellation) -> Result<()> {
    if cancel.is_cancelled() {
        Err(planner_runtime::Error::Cancelled.into())
    } else {
        Ok(())
    }
}

struct CancelHttp<'a> {
    inner: &'a dyn Http,
    cancel: &'a Cancellation,
}
impl Http for CancelHttp<'_> {
    fn core_archive(
        &self,
        url: &str,
        size: u64,
        destination: &Path,
    ) -> planner_runtime::Result<bool> {
        if self.cancel.is_cancelled() {
            return Err(planner_runtime::Error::Cancelled);
        }
        self.inner.core_archive(url, size, destination)
    }
    fn download(
        &self,
        url: &str,
        output: &mut dyn Write,
        max_bytes: u64,
    ) -> planner_runtime::Result<u64> {
        if self.cancel.is_cancelled() {
            return Err(planner_runtime::Error::Cancelled);
        }
        struct Sink<'a> {
            output: &'a mut dyn Write,
            cancel: &'a Cancellation,
        }
        impl Write for Sink<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if self.cancel.is_cancelled() {
                    return Err(std::io::Error::other("maintenance cancelled"));
                }
                self.output.write(bytes)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.output.flush()
            }
        }
        let result = self.inner.download(
            url,
            &mut Sink {
                output,
                cancel: self.cancel,
            },
            max_bytes,
        );
        if self.cancel.is_cancelled() {
            return Err(planner_runtime::Error::Cancelled);
        }
        result
    }
}
fn environment(
    config: &Snapshot,
    context: &Context,
    cancel: &Cancellation,
    a: &Adapters<'_>,
    complete: bool,
) -> Result<(RuntimeReport, Vec<Pin>)> {
    cancelled(cancel)?;
    let root = config.config.maa_core.directory.join("snapshots");
    let store = SnapshotStore::new(&root)?;
    let http = CancelHttp {
        inner: a.archives,
        cancel,
    };
    let dev_override = std::env::var_os("MAA_FULLAUTO_CORE_LIBRARY")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    let core = store.resolve_core(
        config.config.maa_core.core_mode,
        dev_override.as_deref(),
        config.config.maa_core.resource_dir.as_deref(),
        &http,
        a.probe,
    )?;
    let version = core.version;
    let library = core.library;
    let mut resources = Vec::new();
    if let Some(base_root) = &core.base_resource_root {
        resources.push(base_root.clone());
    }
    let mut pins = core.pins;
    if complete {
        let base = config
            .config
            .maa_core
            .resource_dir
            .clone()
            .or_else(|| {
                core.base_resource_root
                    .as_ref()
                    .map(|root| root.join("resource"))
            })
            .ok_or("base resource directory absent")?;
        let resource =
            store.update_resources(&base, &http, VERSION_URL, ARCHIVE_URL, ARCHIVE_PREFIX)?;
        resources.push(resource.snapshot.directory.clone());
        pins.push(resource);
        cancelled(cancel)?;
        let hot = store.prepare_hot_update(&http, HOT_UPDATE)?;
        resources.push(hot.snapshot.directory.clone());
        pins.push(hot);
    }
    cancelled(cancel)?;
    let dependencies = pins
        .iter()
        .map(|p| Dependency {
            root: root.clone(),
            id: p.snapshot.id.clone(),
        })
        .collect();
    let _ = context;
    Ok((
        RuntimeReport {
            dependencies,
            core_version: version,
            library,
            resources,
        },
        pins,
    ))
}
fn resource_check(
    directory: &Path,
    client: &dyn Client,
    cancel: &Cancellation,
) -> Result<ResourceCheck> {
    cancelled(cancel)?;
    cache::reject_reparse(directory)?;
    let version = directory.join("version.json");
    cache::reject_reparse(&version)?;
    if version.metadata()?.len() > 1024 * 1024 {
        return Err("resource version exceeds budget".into());
    }
    let current: Value = serde_json::from_slice(&fs::read(&version)?)?;
    let mut request = HttpRequest::get(VERSION_URL, 1024 * 1024);
    request.required_status = Some(200);
    request.exact_url = true;
    let response = client.send(&request)?;
    cancelled(cancel)?;
    if response.status != 200 || response.url != VERSION_URL || response.body.len() > 1024 * 1024 {
        return Err("resource version source changed or exceeded budget".into());
    }
    let latest: Value = serde_json::from_slice(&response.body)?;
    let parse = |value: &Value| -> Result<chrono::NaiveDateTime> {
        Ok(chrono::NaiveDateTime::parse_from_str(
            value["last_updated"]
                .as_str()
                .ok_or("resource version missing timestamp")?,
            "%Y-%m-%d %H:%M:%S%.f",
        )?)
    };
    let c = parse(&current)?;
    let l = parse(&latest)?;
    Ok(ResourceCheck {
        current: current["last_updated"].as_str().unwrap().into(),
        latest: latest["last_updated"].as_str().unwrap().into(),
        available: l > c,
        directory: directory.into(),
    })
}
/// All adapters are real by default and replaceable in isolated Windows tests.
#[allow(clippy::too_many_arguments)]
pub fn execute_with<R: ProcessRunner, S: SessionProbe>(
    request: &Request,
    config: &Snapshot,
    context: &Context,
    cancel: &Cancellation,
    barriers: &dyn Barriers,
    mumu: Option<&MuMu<R, S>>,
    a: &Adapters<'_>,
) -> Result<Outcome> {
    let admission = request.admission(config)?;
    cancelled(cancel)?;
    if context.operation_id.is_empty()
        || !context.operation_root.is_absolute()
        || !context.cache_directory.is_absolute()
    {
        return Err("maintenance requires absolute private operation/cache paths".into());
    }
    fs::create_dir_all(&context.operation_root)?;
    cache::reject_reparse(&context.operation_root)?;
    let empty = |response| Outcome {
        response,
        pins: vec![],
        asset_pins: vec![],
    };
    match request {
        Request::NewsCollect { budget } => Ok(empty(Response::News(news::collect(
            &context.cache_directory,
            budget,
            cancel,
            a.client,
            a.now,
        )?))),
        Request::AssetsPrepare { options } => {
            let pin = planner_assets::prepare(
                a.client,
                a.exporter,
                &context.cache_directory,
                options,
                cancel,
            )?;
            Ok(Outcome {
                response: Response::Assets(pin.prepared.clone()),
                pins: vec![],
                asset_pins: vec![pin],
            })
        }
        Request::ActivityFetch => {
            let store = SnapshotStore::new(&config.config.maa_core.directory.join("snapshots"))?;
            let http = CancelHttp {
                inner: a.archives,
                cancel,
            };
            let hot = store.prepare_hot_update(&http, HOT_UPDATE)?;
            let bytes = fs::read(hot.snapshot.directory.join("gui/StageActivityV2.json"))?;
            let document: Value = serde_json::from_slice(&bytes)?;
            let data = planner_planning::activity::parse_activity_data(&document)?;
            let catalog =
                planner_assets::catalog::load(a.client, &context.cache_directory, cancel)?;
            let regions =
                planner_planning::catalog::activity_regions(&data, &catalog.game, (a.now)())?;
            let report = ActivityReport {
                lifetimes: crate::activity_state::catalog_windows(&catalog.game.activity_table),
                source_sha256: planner_assets::sha256(&bytes),
                data,
                regions,
                catalog_commit: catalog.game.commit,
            };
            Ok(Outcome {
                response: Response::Activity(report),
                pins: vec![hot],
                asset_pins: vec![],
            })
        }
        Request::RuntimeEnsure | Request::RuntimePrepare => {
            let (report, pins) = environment(
                config,
                context,
                cancel,
                a,
                matches!(request, Request::RuntimePrepare),
            )?;
            Ok(Outcome {
                response: Response::Runtime(report),
                pins,
                asset_pins: vec![],
            })
        }
        Request::ResourcePrepareAndCheck | Request::ResourceUpdate => {
            let (mut directory, mut pins) = if let Some(base) = &config.config.maa_core.resource_dir
            {
                (base.clone(), vec![])
            } else {
                let (report, pins) = environment(config, context, cancel, a, false)?;
                (report.resources[0].join("resource"), pins)
            };
            if matches!(request, Request::ResourceUpdate) {
                let store =
                    SnapshotStore::new(&config.config.maa_core.directory.join("snapshots"))?;
                let http = CancelHttp {
                    inner: a.archives,
                    cancel,
                };
                let resource = store.update_resources(
                    &directory,
                    &http,
                    VERSION_URL,
                    ARCHIVE_URL,
                    ARCHIVE_PREFIX,
                )?;
                directory = resource.snapshot.directory.join("resource");
                pins.push(resource);
            }
            let report = resource_check(&directory, a.client, cancel)?;
            Ok(Outcome {
                response: Response::Resource(report),
                pins,
                asset_pins: vec![],
            })
        }
        Request::CacheClean => {
            let cleanup = &config.config.cleanup;
            let policy = cache::Policy {
                enabled: true,
                apk_days: cleanup.apk_days,
                download_days: cleanup.download_days,
                cache_days: cleanup.cache_days,
                core_keep: cleanup.core_keep as usize,
            };
            let mut protected = context.protection_paths.clone();
            protected.extend([
                context.operation_root.clone(),
                config.config.skland.auth_dir.clone(),
            ]);
            // The actor supplies unresolved and active roots; do not infer them from age.
            if context.protection_paths.is_empty() {
                return Err("cache cleanup requires actor protection paths".into());
            }
            let mut roots = context.snapshot_roots.clone();
            let main = config.config.maa_core.directory.join("snapshots");
            if !roots.contains(&main) {
                roots.push(main);
            }
            let now = SystemTime::UNIX_EPOCH
                .checked_add(Duration::from_secs(
                    (a.now)()
                        .try_into()
                        .map_err(|_| "maintenance clock predates epoch")?,
                ))
                .ok_or("maintenance clock overflow")?;
            let report = cache::clean(
                &context.cache_directory,
                &roots,
                &policy,
                &Protection { paths: protected },
                now,
            )?;
            cancelled(cancel)?;
            if let Some(workspace) = &context.workspace_dir {
                let mut active = context.active_operation_ids.clone();
                active.insert(context.operation_id.clone());
                let _ = crate::retention::sweep_disk(workspace, cleanup, &active, (a.now)());
            }
            cancelled(cancel)?;
            Ok(empty(Response::Cache(report)))
        }
        Request::GameInspect { .. } | Request::GameUpdate => {
            let mumu = mumu.ok_or("game maintenance missing MuMu transport")?;
            let latest = game_update::latest_apk(a.client, cancel, (a.now)())?;
            let profiles = admission
                .profiles
                .iter()
                .map(|name| {
                    let p = config
                        .config
                        .profiles
                        .iter()
                        .find(|p| p.name == *name)
                        .unwrap();
                    (p.name.clone(), p.emulator_name().to_owned())
                })
                .collect();
            let plan = UpdatePlan {
                profiles,
                install: matches!(request, Request::GameUpdate),
                exclusions: context.apk_exclusions.clone(),
                cache_directory: context.cache_directory.join("apk"),
            };
            let report =
                game_update::process(mumu, a.client, latest, &plan, cancel, &mut |notice| {
                    barriers.before_install(notice).map_err(barrier_error)
                })?;
            Ok(empty(Response::Game(GameReport {
                latest: report.latest,
                recovery_required: report
                    .units
                    .iter()
                    .any(|unit| unit.status == UnitStatus::RecoveryRequired),
                units: report
                    .units
                    .into_iter()
                    .map(|apk| {
                        let resources = match apk.status {
                            UnitStatus::UpdatedResourcesPending => {
                                ResourceStatus::Pending { reason: None }
                            }
                            UnitStatus::RecoveryRequired => ResourceStatus::Pending {
                                reason: apk.reason.clone(),
                            },
                            _ => ResourceStatus::NotRequested,
                        };
                        GameUnit { apk, resources }
                    })
                    .collect(),
            })))
        }
        Request::GameResources {
            profile,
            target,
            instance_index,
        } => {
            let mumu = mumu.ok_or("game maintenance missing MuMu transport")?;
            run_game_resources(
                mumu,
                profile,
                target,
                *instance_index,
                config,
                context,
                cancel,
                barriers,
                a,
            )
        }
    }
}

fn barrier_error(error: Box<dyn std::error::Error + Send + Sync>) -> planner_runtime::Error {
    planner_runtime::Error::Runtime(error.to_string())
}

pub fn readiness_nodes(poll_interval: u32) -> Result<Value> {
    if ![10, 30, 60].contains(&poll_interval) {
        return Err("resource readiness poll interval must be 10, 30 or 60 seconds".into());
    }
    let n = |name: &str| format!("Planner@GameResources@{name}");
    Ok(json!({
        CHECK_NODE:{"algorithm":"JustReturn","next":[READY_NODE,n("DownloadPrompt"),n("Wait")]},
        READY_NODE:{"baseTask":"GameStart","template":"GameStart.png","action":"DoNothing","next":[],"sub":[],"onErrorNext":[],"exceededNext":[],"reduceOtherTimes":[],"postDelay":0},
        n("Wait"):{"algorithm":"JustReturn","action":"DoNothing","postDelay":poll_interval*1000,"maxTimes":2147483647,"next":[CHECK_NODE]},
        n("DownloadPrompt"):{"algorithm":"OcrDetect","text":["下载资源","资源下载","资源更新","更新资源","客户端资源"],"roi":[200,150,880,350],"action":"DoNothing","next":[n("ConfirmDownload"),n("Wait")]},
        n("ConfirmDownload"):{"algorithm":"OcrDetect","text":["确定","确认","开始下载","立即下载"],"fullMatch":true,"roi":[550,350,650,260],"action":"ClickSelf","postDelay":1000,"next":[n("Wait")]}
    }))
}
#[allow(clippy::too_many_arguments)]
fn prepare_readiness<R: ProcessRunner, S: SessionProbe>(
    mumu: &MuMu<R, S>,
    profile: &str,
    index: u32,
    target: ApkInfo,
    config: &Snapshot,
    context: &Context,
    environment: &RuntimeReport,
    cancel: &Cancellation,
) -> Result<ReadinessNotice> {
    let p = config
        .config
        .profiles
        .iter()
        .find(|p| p.name == profile && p.enabled)
        .ok_or("readiness profile disappeared")?;
    let mapping = mumu::match_profiles(
        &[(profile.into(), p.emulator_name().into())],
        &mumu.instances()?,
    )?;
    let instance = &mapping[profile];
    if instance.index != index {
        return Err("emulator binding changed after APK observation".into());
    }
    let ready = mumu.wait_ready(
        instance,
        cancel,
        Duration::from_secs(180),
        Duration::from_secs(2),
    )?;
    let root = context.operation_root.join("resource-ready-0");
    fs::create_dir(&root)?;
    cache::reject_reparse(&root)?;
    let private = root.join("private");
    fs::create_dir_all(private.join("resource/tasks"))?;
    let mut tasks = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(private.join("resource/tasks/game-resources.json"))?;
    tasks.write_all(&serde_json::to_vec(&readiness_nodes(
        config.config.game_update.poll_interval,
    )?)?)?;
    tasks.sync_all()?;
    let work_dir = root.join("work");
    fs::create_dir(&work_dir)?;
    let mut resources = environment.resources.clone();
    resources.push(private);
    let spec = RunSpec {
        attempt_id: format!("{}-ready-0", context.operation_id),
        library: environment.library.clone(),
        expected_core_version: environment.core_version.clone(),
        resources,
        work_dir: work_dir.clone(),
        callbacks: work_dir.join("callbacks.jsonl"),
        transport: planner_runtime::device::CoreTransport::mumu12(mumu.root.clone(), ready.index),
        adb: config
            .config
            .maa_core
            .adb_path
            .clone()
            .unwrap_or_else(|| mumu.root.join("nx_main/adb.exe")),
        address: ready.address.ok_or("readiness ADB address absent")?,
        touch_mode: config.config.maa_core.touch_mode.clone(),
        client_type: "Official".into(),
        tasks: vec![
            Task {
                name: "Custom".into(),
                params: json!({"task_names":[CHECK_NODE]}),
            },
            Task {
                name: "CloseDown".into(),
                params: json!({"client_type":"Official"}),
            },
        ],
        core: Default::default(),
        ocr: config.config.maa_core.ocr.clone(),
        instance_options: BTreeMap::new(),
        execution_timeout_seconds: config.config.game_update.resource_timeout as u64,
    };
    spec.validate()?;
    Ok(ReadinessNotice {
        operation_id: context.operation_id.clone(),
        ordinal: 0,
        profile: profile.into(),
        target,
        spec,
        dependencies: environment.dependencies.clone(),
        worker_root: root.join("worker"),
    })
}
/// A chain completion alone is insufficient: require the bound yellow START
/// recognition after this custom task starts and before its clean completion.
pub fn readiness_proof(notice: &ReadinessNotice, report: &RunReport) -> Result<Vec<Evidence>> {
    if report.attempt_id != notice.spec.attempt_id
        || report.callbacks != notice.spec.callbacks
        || !report.enhanced_screenshot
        || !matches!(report.outcome, TransportOutcome::ChainsCompleted)
        || report.task_ids.len() != 2
        || report.task_ids[0] <= 0
        || report.task_ids[0] == report.task_ids[1]
    {
        return Err("resource readiness transport identity is incomplete".into());
    }
    cache::reject_reparse(&report.callbacks)?;
    if report.callbacks.metadata()?.len() > 64 * 1024 * 1024 {
        return Err("readiness callbacks exceed budget".into());
    }
    let mut reader = BufReader::new(fs::File::open(&report.callbacks)?);
    let mut line = vec![];
    let mut number = 0;
    let mut started = false;
    let mut ready = vec![];
    let mut complete = false;
    let mut failed = false;
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(1024 * 1024 + 1)
            .read_until(b'\n', &mut line)?
            == 0
        {
            break;
        }
        number += 1;
        if line.len() > 1024 * 1024 || line.last() != Some(&b'\n') {
            return Err("invalid or oversized readiness callback record".into());
        }
        let event: CallbackEvent = serde_json::from_slice(&line)?;
        if event.payload["taskid"].as_i64() != Some(report.task_ids[0] as i64)
            || event.payload["taskchain"].as_str() != Some("Custom")
        {
            continue;
        }
        if event.message == 10001 {
            if started {
                failed = true;
            }
            started = true;
        }
        if event.message == 10000 || (event.message == 20000 && !ready.is_empty()) {
            failed = true;
        }
        let task = event
            .payload
            .pointer("/details/task")
            .and_then(Value::as_str);
        // MaaCore can report the name relative to the Custom task graph.
        let scoped_ready = task == Some("Ready")
            && event.payload["pre_task"].as_str() == Some(CHECK_NODE)
            && matches!(
                event.payload["first"].as_array().map(Vec::as_slice),
                Some([root]) if root.as_str() == Some(CHECK_NODE)
            );
        if event.message == 20002
            && started
            && !complete
            && event.payload["subtask"].as_str() == Some("ProcessTask")
            && (task == Some(READY_NODE) || scoped_ready)
        {
            ready.push(Evidence {
                callback_log: report.callbacks.clone(),
                line: number,
                observed_at_ms: event.received_at_ms,
            });
        }
        if event.message == 10002 && started {
            complete = true;
        }
    }
    if number != report.callback_count || !started || !complete || failed || ready.is_empty() {
        return Err("no clean yellow START resource readiness evidence".into());
    }
    Ok(ready)
}

fn launch_official_game(
    runner: &dyn ProcessRunner,
    adb: &Path,
    address: &str,
    cancel: &Cancellation,
) -> Result<()> {
    const MAIN: &str = "android.intent.action.MAIN";
    const LAUNCHER: &str = "android.intent.category.LAUNCHER";
    let launcher = runner
        .run(&invocation(
            adb,
            &[
                "-s",
                address,
                "shell",
                "cmd",
                "package",
                "resolve-activity",
                "--brief",
                "-a",
                MAIN,
                "-c",
                LAUNCHER,
                "-p",
                game_update::PACKAGE,
            ],
            Duration::from_secs(10),
        ))
        .map_err(|error| format!("official game launcher lookup failed: {error}"))?;
    let component = std::str::from_utf8(&launcher.stdout)
        .ok()
        .and_then(|text| text.lines().map(str::trim).rfind(|line| !line.is_empty()))
        .filter(|line| {
            line.split_once('/').is_some_and(|(package, class)| {
                package == game_update::PACKAGE
                    && !class.is_empty()
                    && class
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'$'))
            })
        })
        .ok_or("Android did not resolve an official game launcher component")?;
    cancelled(cancel)?;

    // ADB's shell command joins the arguments on Android. Quote the activity for inner classes.
    let component = format!("'{component}'");
    let output = runner
        .run(&invocation(
            adb,
            &[
                "-s", address, "shell", "am", "start", "-W", "-a", MAIN, "-c", LAUNCHER, "-n",
                &component,
            ],
            Duration::from_secs(60),
        ))
        .map_err(|error| format!("official game launch command failed: {error}"))?;
    if !std::str::from_utf8(&output.stdout).is_ok_and(|text| {
        text.lines().any(|line| {
            line.trim()
                .split_once(':')
                .is_some_and(|(key, value)| key == "Status" && value.trim() == "ok")
        })
    }) {
        return Err("Android did not confirm official game launch".into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_game_resources<R: ProcessRunner, S: SessionProbe>(
    mumu: &MuMu<R, S>,
    profile: &str,
    target: &ApkInfo,
    index: u32,
    config: &Snapshot,
    context: &Context,
    cancel: &Cancellation,
    barriers: &dyn Barriers,
    a: &Adapters<'_>,
) -> Result<Outcome> {
    let mut recovery_required = false;
    let mut pins = Vec::new();
    let result = (|| -> Result<ResourceStatus> {
        let profile_config = config
            .config
            .profiles
            .iter()
            .find(|p| p.enabled && p.name == profile)
            .ok_or("readiness profile missing")?;
        let mapping = mumu::match_profiles(
            &[(profile.into(), profile_config.emulator_name().into())],
            &mumu.instances()?,
        )?;
        let instance = &mapping[profile];
        if instance.index != index {
            return Err("emulator binding changed after APK update".into());
        }
        mumu.sessions.check(&mumu.root, index)?;
        game_update::verify_install_target(mumu, instance, target)?;
        let (environment, prepared) = environment(config, context, cancel, a, true)?;
        pins = prepared;
        let notice = prepare_readiness(
            mumu,
            profile,
            index,
            target.clone(),
            config,
            context,
            &environment,
            cancel,
        )?;
        barriers.before_readiness(&notice)?;
        cancelled(cancel)?;
        let mut launched = false;
        let mut before_admit = || -> Result<()> {
            cancelled(cancel)?;
            barriers.before_worker_admission(&notice)?;
            let p = profile_config;
            let mapping = mumu::match_profiles(
                &[(p.name.clone(), p.emulator_name().into())],
                &mumu.instances()?,
            )?;
            if mapping[&p.name].index != index {
                return Err("readiness instance changed before admission".into());
            }
            let current = mumu.wait_ready(
                &mapping[&p.name],
                cancel,
                Duration::from_secs(180),
                Duration::from_secs(2),
            )?;
            if current.address.as_deref() != Some(&notice.spec.address) {
                return Err("readiness ADB identity changed".into());
            }
            mumu.sessions.check(&mumu.root, index)?;
            game_update::verify_install_target(mumu, &current, target)?;
            cancelled(cancel)?;
            launch_official_game(&mumu.runner, &notice.spec.adb, &notice.spec.address, cancel)?;
            launched = true;
            cancelled(cancel)
        };
        let exit = a.readiness.run(&notice, cancel, &mut before_admit)?;
        if exit.recovery_required {
            recovery_required = true;
            return Err(exit
                .reason
                .unwrap_or_else(|| "readiness worker ownership is uncertain".into())
                .into());
        }
        if !launched {
            return Err(exit
                .reason
                .unwrap_or_else(|| "readiness worker never admitted game launch".into())
                .into());
        }
        let run = exit.report.ok_or_else(|| {
            exit.reason
                .unwrap_or_else(|| "readiness worker returned no transport report".into())
        })?;
        let evidence = readiness_proof(&notice, &run)?;
        cancelled(cancel)?;
        Ok(ResourceStatus::Ready {
            target: target.clone(),
            evidence,
            report: run,
        })
    })();
    let resources = result.unwrap_or_else(|error| ResourceStatus::Pending {
        reason: Some(error.to_string()),
    });
    Ok(Outcome {
        response: Response::GameResources(GameResourcesReport {
            profile: profile.into(),
            resources,
            recovery_required,
        }),
        pins,
        asset_pins: vec![],
    })
}
impl ReadinessRunner for NativeReadiness {
    fn run(
        &self,
        notice: &ReadinessNotice,
        cancel: &Cancellation,
        before_admit: &mut dyn FnMut() -> Result<()>,
    ) -> Result<ReadinessExit> {
        cancelled(cancel)?;
        let mut worker = Worker::spawn(&self.executable, &notice.spec, &notice.worker_root)?;
        let deadline =
            Instant::now() + Duration::from_secs(notice.spec.execution_timeout_seconds + 180);
        let mut stopping = None;
        let mut reason = None;
        let result = (|| -> Result<ReadinessExit> {
            loop {
                if (cancel.is_cancelled() || Instant::now() >= deadline) && stopping.is_none() {
                    let _ = worker.cancel();
                    stopping = Some(Instant::now());
                    reason = Some(
                        if cancel.is_cancelled() {
                            "resource readiness cancelled"
                        } else {
                            "resource readiness deadline exceeded"
                        }
                        .into(),
                    );
                }
                match worker.poll() {
                    Ok(events) => {
                        for event in events {
                            if matches!(event, Event::Ready) {
                                if stopping.is_none() {
                                    if let Err(error) = before_admit() {
                                        reason = Some(error.to_string());
                                        let _ = worker.admit(false);
                                        stopping = Some(Instant::now());
                                    } else {
                                        worker.admit(true)?;
                                    }
                                } else {
                                    let _ = worker.admit(false);
                                }
                            }
                        }
                    }
                    Err(error) => {
                        reason.get_or_insert_with(|| error.to_string());
                        if stopping.is_none() {
                            let _ = worker.cancel();
                            stopping = Some(Instant::now());
                        }
                    }
                }
                if let Some(status) = worker.try_exit()? {
                    let _ = worker.poll();
                    let report = worker.report().cloned();
                    let clean = status.success() && worker.failure().is_none();
                    return Ok(ReadinessExit {
                        report: report.filter(|_| clean),
                        recovery_required: false,
                        reason: reason.or_else(|| worker.failure().map(str::to_owned)),
                    });
                }
                if stopping.is_some_and(|at| at.elapsed() >= Duration::from_secs(10)) {
                    let _ = worker.request_termination();
                    let observed = wait_for_exit(&mut worker);
                    return Ok(ReadinessExit {
                        report: worker.report().cloned(),
                        recovery_required: !observed,
                        reason: Some(if observed {"readiness worker exited after forced termination"}else{"readiness termination requested; exit remains unconfirmed; retain pins and instance isolation"}.into()),
                    });
                }
                if let Some(at) = stopping {
                    worker.wait_for_activity(Duration::from_secs(10).saturating_sub(at.elapsed()));
                } else {
                    worker.wait_for_activity_or_cancel(
                        deadline.saturating_duration_since(Instant::now()),
                        cancel,
                    );
                }
            }
        })();
        if result.is_err() {
            let _ = worker.cancel();
            let _ = worker.request_termination();
            if !wait_for_exit(&mut worker) {
                return Ok(ReadinessExit{report:worker.report().cloned(),recovery_required:true,reason:Some("readiness termination requested after protocol failure; exit remains unconfirmed; retain pins and instance isolation".into())});
            }
        }
        result
    }
}

fn wait_for_exit(worker: &mut Worker) -> bool {
    // Exit must be observed before releasing pins and instance isolation.
    matches!(
        worker.wait_for_process_exit(Duration::from_secs(5)),
        Ok(true)
    )
}

pub fn next_update_at(
    config: &planner_core::config::GameUpdate,
    now: i64,
    inclusive: bool,
) -> Result<i64> {
    use chrono::TimeZone;
    let local = chrono::DateTime::from_timestamp(now, 0)
        .ok_or("invalid maintenance clock")?
        .with_timezone(&chrono_tz::Asia::Shanghai);
    let time = planner_core::config::parse_time(&config.time)?;
    let mut date = local.date_naive();
    let candidate = chrono_tz::Asia::Shanghai
        .from_local_datetime(&date.and_time(time))
        .single()
        .ok_or("ambiguous maintenance timestamp")?
        .timestamp();
    if candidate < now || (!inclusive && candidate == now) {
        date = date.succ_opt().ok_or("maintenance date overflow")?;
    }
    Ok(chrono_tz::Asia::Shanghai
        .from_local_datetime(&date.and_time(time))
        .single()
        .ok_or("ambiguous maintenance timestamp")?
        .timestamp())
}
