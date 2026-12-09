//! Preparation is blocking but runs outside the actor. Workers remain on the actor thread.
use crate::Result;
use planner_core::config::Snapshot;
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    core::{RunReport, RunSpec, Task},
    mumu::{MuMu, NativeSessions},
    process::NativeRunner,
    snapshots::{Pin, PublicHttp, WorkerProbe},
    worker::{Event, Worker},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Execution {
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulator: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub yield_to_schedule: bool,
    pub idempotency_key: String,
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub attachments: BTreeMap<String, String>,
    #[serde(default)]
    pub latest_start_at: Option<i64>,
    #[serde(default = "timeout")]
    pub execution_timeout: u64,
}
fn timeout() -> u64 {
    7200
}
impl Execution {
    pub fn validate(&self) -> Result<()> {
        if self.profile.is_empty()
            || self.emulator.as_ref().is_some_and(|name| {
                !self.yield_to_schedule
                    || name.is_empty()
                    || name.len() > 200
                    || name.trim() != name
                    || name.chars().any(char::is_control)
            })
            || self.idempotency_key.is_empty()
            || self.idempotency_key.len() > 200
            || self.tasks.is_empty()
            || self.tasks.len() > 100
            || !(1..=86400).contains(&self.execution_timeout)
        {
            return Err("invalid static execution parameters".into());
        }
        let mut bytes = 0;
        for (name, body) in &self.attachments {
            planner_runtime::snapshots::safe_path(name)?;
            bytes += body.len();
            if bytes > 512 * 1024 {
                return Err("attachments exceed budget".into());
            }
        }
        for task in &self.tasks {
            task.validate()?;
            validate_files(&task.params, &self.attachments)?;
        }
        Ok(())
    }
}
fn validate_files(value: &serde_json::Value, attachments: &BTreeMap<String, String>) -> Result<()> {
    match value {
        serde_json::Value::Object(map) => {
            for (key, value) in map {
                if key == "filename"
                    && !value.as_str().is_some_and(|s| {
                        s.strip_prefix("attachment:")
                            .is_some_and(|name| attachments.contains_key(name))
                    })
                {
                    return Err("filenames must use frozen attachment references".into());
                }
                validate_files(value, attachments)?;
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                validate_files(value, attachments)?;
            }
        }
        serde_json::Value::String(value) => {
            if let Some(name) = value.strip_prefix("attachment:")
                && !attachments.contains_key(name)
            {
                return Err("attachment reference missing".into());
            }
        }
        _ => {}
    }
    Ok(())
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dependency {
    pub root: PathBuf,
    pub id: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetDependency {
    pub cache: PathBuf,
    pub id: String,
    pub budget: u64,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Binding {
    #[serde(default)]
    pub activity_lifetimes: Vec<crate::activity_state::Lifetime>,
    pub profile: String,
    pub emulator_name: String,
    pub dependencies: Vec<Dependency>,
    #[serde(default)]
    pub business_manifest: Vec<planner_planning::daily::AdmittedBusiness>,
    #[serde(default)]
    pub activity_scope: Vec<planner_planning::daily::PreparationActivityScope>,
    #[serde(default)]
    pub diagnostics: Vec<planner_planning::daily::PreparationDiagnostic>,
    #[serde(default)]
    pub asset_dependencies: Vec<AssetDependency>,
    #[serde(default)]
    pub executor_request: Option<planner_execution::request::ExecutorRequest>,
    pub spec: Option<RunSpec>,
}
pub struct Prepared {
    pub binding: Binding,
    pub pins: Vec<std::sync::Arc<Pin>>,
    pub asset_pins: Vec<std::sync::Arc<planner_assets::SnapshotPin>>,
    /// A real pure preparation result; actor completes it without creating/admitting any process.
    pub initial_report: Option<crate::daily::BusinessReport>,
}
impl Prepared {
    pub fn spec(&self) -> Result<&RunSpec> {
        self.binding
            .spec
            .as_ref()
            .ok_or_else(|| "prepared execution lacks spec".into())
    }
}
pub trait ManagedWorker {
    fn set_wake(&mut self, _wake: planner_runtime::worker::Wake) {}
    fn business_report(&self) -> Option<crate::daily::BusinessReport> {
        None
    }
    fn request_yield(&mut self) -> Result<()> {
        Ok(())
    }
    fn daily_signals(&mut self) -> Vec<crate::daily::Signal> {
        Vec::new()
    }
    fn intent_reply(&mut self, _query_id: &str, _allowed: bool) -> Result<()> {
        Err("daily intent handshake unavailable".into())
    }
    fn poll(&mut self) -> Result<Vec<Event>>;
    fn admit(&mut self, allowed: bool) -> Result<()>;
    fn cancel(&mut self) -> Result<()>;
    fn try_exit(&mut self) -> Result<Option<bool>>;
    fn report(&self) -> Option<RunReport>;
    fn failure(&self) -> bool;
    fn terminate(&mut self) -> Result<()>;
    fn close_control(&mut self) {}
    fn request_termination(&mut self) -> Result<()> {
        self.terminate()
    }
}
impl ManagedWorker for Worker {
    fn set_wake(&mut self, wake: planner_runtime::worker::Wake) {
        Worker::set_wake(self, wake);
    }
    fn poll(&mut self) -> Result<Vec<Event>> {
        Ok(Worker::poll(self)?)
    }
    fn admit(&mut self, allowed: bool) -> Result<()> {
        Ok(Worker::admit(self, allowed)?)
    }
    fn cancel(&mut self) -> Result<()> {
        Ok(Worker::cancel(self)?)
    }
    fn try_exit(&mut self) -> Result<Option<bool>> {
        Ok(Worker::try_exit(self)?.map(|status| status.success()))
    }
    fn report(&self) -> Option<RunReport> {
        Worker::report(self).cloned()
    }
    fn failure(&self) -> bool {
        Worker::failure(self).is_some()
    }
    fn terminate(&mut self) -> Result<()> {
        Ok(Worker::terminate(self)?)
    }
    fn close_control(&mut self) {
        Worker::close_control(self);
    }
    fn request_termination(&mut self) -> Result<()> {
        Ok(Worker::request_termination(self)?)
    }
}
pub type EmulatorStartup = Box<dyn FnOnce(&Cancellation) -> Result<()> + Send>;

pub trait Runtime: Send + Sync + 'static {
    fn emulator_startup(&self, _snapshot: &Snapshot) -> Option<EmulatorStartup> {
        None
    }

    fn audit_account(
        &self,
        _snapshot: &Snapshot,
        _profile: &str,
        _cancel: &Cancellation,
    ) -> Result<skland_api::CharacterInfo> {
        Err("Skland audit unavailable".into())
    }
    fn account_available(&self) -> bool {
        false
    }
    fn account(
        &self,
        _config: &Snapshot,
        _profile: &str,
        _now: i64,
        _cancel: &Cancellation,
    ) -> Result<serde_json::Value> {
        Err("account observation unavailable".into())
    }
    fn now(&self) -> i64 {
        chrono::Utc::now().timestamp()
    }
    fn daily_available(&self) -> bool {
        false
    }
    fn prepare_daily(
        &self,
        _request: &crate::daily::DailyRequest,
        _config: &Snapshot,
        _root: &Path,
        _cancel: &Cancellation,
    ) -> std::result::Result<Prepared, crate::daily::DailyFailure> {
        Err(crate::daily::DailyFailure {
            kind: crate::daily::FailureKind::Unavailable,
        })
    }
    fn prepare_daily_logged(
        &self,
        request: &crate::daily::DailyRequest,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
        _sink: &crate::logging::Sink<'_>,
    ) -> std::result::Result<Prepared, crate::daily::DailyFailure> {
        self.prepare_daily(request, config, root, cancel)
    }
    fn prepare(
        &self,
        id: &str,
        execution: &Execution,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
    ) -> Result<Prepared>;
    fn prepare_logged(
        &self,
        id: &str,
        execution: &Execution,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
        _sink: &crate::logging::Sink<'_>,
    ) -> Result<Prepared> {
        self.prepare(id, execution, config, root, cancel)
    }
    fn start(&self, prepared: &Prepared, root: &Path) -> Result<Box<dyn ManagedWorker>>;
    fn start_daily(&self, prepared: &Prepared, root: &Path) -> Result<Box<dyn ManagedWorker>> {
        self.start(prepared, root)
    }
    fn emulators(&self, config: &Snapshot) -> Result<serde_json::Value>;
}
pub struct NativeRuntime {
    pub executable: PathBuf,
    pub public: crate::production::public::Preparation,
}
fn rewrite(value: &mut serde_json::Value, root: &Path) -> Result<()> {
    match value {
        serde_json::Value::Object(map) => {
            for value in map.values_mut() {
                rewrite(value, root)?;
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                rewrite(value, root)?;
            }
        }
        serde_json::Value::String(text) => {
            if let Some(name) = text.strip_prefix("attachment:") {
                *text = root
                    .join(name)
                    .to_str()
                    .ok_or("attachment path is not UTF8")?
                    .into();
            }
        }
        _ => {}
    }
    Ok(())
}
/// Unified emulator factory: daemon modules obtain a `DeviceProvider` here instead of
/// coupling directly to a concrete emulator backend.
pub(crate) fn open_device_provider(
    config: &planner_core::config::Config,
) -> Result<Box<dyn planner_runtime::device::DeviceProvider>> {
    let root = std::fs::canonicalize(planner_runtime::mumu::locate_root(
        config.mumu.path.as_deref(),
    )?)?;
    Ok(Box::new(MuMu::discover(
        root,
        NativeRunner,
        NativeSessions,
    )?))
}

impl Runtime for NativeRuntime {
    #[cfg(windows)]
    fn emulator_startup(&self, snapshot: &Snapshot) -> Option<EmulatorStartup> {
        if !snapshot
            .config
            .profiles
            .iter()
            .any(|profile| profile.enabled)
        {
            return None;
        }
        let config = snapshot.config.clone();
        Some(Box::new(move |cancel| {
            Ok(crate::service::launch_bound_mumu(&config, || {
                cancel.is_cancelled()
            })?)
        }))
    }
    fn daily_available(&self) -> bool {
        self.executable.is_file()
    }
    fn prepare_daily(
        &self,
        request: &crate::daily::DailyRequest,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
    ) -> std::result::Result<Prepared, crate::daily::DailyFailure> {
        self.prepare_daily_logged(request, config, root, cancel, &|_| {})
    }
    fn prepare_daily_logged(
        &self,
        request: &crate::daily::DailyRequest,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
        sink: &crate::logging::Sink<'_>,
    ) -> std::result::Result<Prepared, crate::daily::DailyFailure> {
        use crate::daily::{DailyFailure, FailureKind};
        let fail = |kind| DailyFailure { kind };
        if !self.daily_available() {
            return Err(fail(FailureKind::Unavailable));
        }
        let now = self.now();
        if now >= request.occurrence.expires_at {
            return Err(fail(FailureKind::Expired));
        }
        let channel = format!("profile:{}", request.occurrence.profile);
        let emit = |level: &str, stage: &str, message: &str| {
            sink(crate::logging::record(&channel, level, stage, message))
        };
        let mut stage = "emulator";
        let result = (|| -> Result<Prepared> {
            let settings = &config.config;
            let profile = settings
                .profiles
                .iter()
                .find(|p| p.enabled && p.name == request.occurrence.profile)
                .ok_or("daily profile unavailable")?;
            let device = open_device_provider(settings)?;
            stage = "resources";
            let client = planner_runtime::http::PublicClient::new()?;
            let snapshot_http = crate::production::SnapshotHttp::public(&client, cancel);
            let progress_http = crate::logging::ProgressHttp {
                quiet_small: true,
                inner: &snapshot_http,
                sink,
            };
            let batch = self
                .public
                .check(
                    config,
                    &client,
                    &planner_assets::NativeExporter,
                    &progress_http,
                    &WorkerProbe {
                        executable: self.executable.clone(),
                        runner: NativeRunner,
                    },
                    cancel,
                    &|| self.now(),
                    &|phase, message| {
                        if !matches!(phase, "core" | "resources" | "hot_update") {
                            sink(crate::logging::record("daemon", "info", phase, message));
                        }
                    },
                )
                .inspect_err(|error| {
                    sink(crate::logging::record(
                        "daemon",
                        "error",
                        "resources",
                        crate::logging::safe_failure(error.as_ref()),
                    ));
                })?;
            let environment = &batch.environment;
            sink(crate::logging::record(
                "daemon",
                "info",
                "resources",
                &format!(
                    "Core {}、公共资源与热更新已就绪。",
                    environment.core_version
                ),
            ));
            stage = "emulator";
            let ready = device.wait_ready(
                profile.emulator_name(),
                cancel,
                Duration::from_secs(180),
                Duration::from_secs(2),
            )?;
            stage = "planning";
            let data = crate::production::load_data(
                config,
                request,
                environment,
                &crate::account::NativeSource::default(),
                &client,
                &batch.inputs,
                &|| self.now(),
                cancel,
            )?;
            let template = RunSpec {
                attempt_id: request.attempt_id.clone(),
                library: environment.library.clone(),
                expected_core_version: environment.core_version.clone(),
                resources: vec![],
                work_dir: root.join("execution"),
                callbacks: root.join("execution/callbacks.jsonl"),
                transport: ready.transport,
                adb: settings.maa_core.adb_path.clone().unwrap_or(ready.adb),
                address: ready.address,
                touch_mode: settings.maa_core.touch_mode.clone(),
                client_type: request
                    .occurrence
                    .definition
                    .schedule
                    .client_type
                    .clone()
                    .unwrap_or_else(|| "Official".into()),
                tasks: vec![],
                core: Default::default(),
                ocr: None,
                instance_options: BTreeMap::new(),
                execution_timeout_seconds: u64::from(
                    request.occurrence.definition.schedule.execution_timeout,
                ),
            };
            stage = "assembly";
            crate::production::assemble(
                request,
                root,
                environment.clone(),
                data,
                &template,
                profile.emulator_name(),
                &|| self.now(),
                cancel,
            )
        })();
        if let Ok(prepared) = &result {
            for diagnostic in prepared.binding.diagnostics.iter().take(32) {
                let message = match diagnostic.kind.as_str() {
                    "source:account" => "账号数据获取或认证检查失败，相关业务可能无法执行。",
                    "source:catalog" => "游戏目录数据获取失败，相关业务可能无法执行。",
                    "source:copilot" => "作业数据获取失败，相关作战业务可能无法执行。",
                    "copilot:missing" => &diagnostic.reason,
                    "source:navigation" => "活动导航资源准备失败，相关业务可能无法执行。",
                    _ => "部分业务准备存在诊断信息，请查看该次任务的执行记录。",
                };
                emit("warning", "planning", message);
            }
        }
        result.map_err(|error| {
            let detail = match error.downcast_ref::<planner_planning::Error>() {
                Some(planner_planning::Error::GraphAsset(detail)) => detail,
                _ => crate::logging::safe_failure(error.as_ref()),
            };
            emit("error", stage, &format!("准备阶段失败。{detail}"));
            fail(crate::production::failure_kind(
                error.as_ref(),
                cancel.is_cancelled(),
            ))
        })
    }
    fn start_daily(&self, prepared: &Prepared, root: &Path) -> Result<Box<dyn ManagedWorker>> {
        let request = prepared
            .binding
            .executor_request
            .as_ref()
            .ok_or("daily executor request missing")?;
        Ok(Box::new(crate::production::ManagedExecutor::spawn(
            &self.executable,
            request,
            &root.join("worker"),
            root.join("daily-plan.json").to_string_lossy().into_owned(),
        )?))
    }
    fn audit_account(
        &self,
        snapshot: &Snapshot,
        profile: &str,
        cancel: &Cancellation,
    ) -> Result<skland_api::CharacterInfo> {
        Ok(crate::account::NativeSource::default()
            .read(snapshot, profile, cancel, true)?
            .info)
    }
    fn account_available(&self) -> bool {
        true
    }
    fn account(
        &self,
        config: &Snapshot,
        profile: &str,
        now: i64,
        cancel: &Cancellation,
    ) -> Result<serde_json::Value> {
        use crate::account::Source;
        Ok(crate::account::NativeSource::default()
            .fetch(config, profile, now, cancel)?
            .context()?)
    }
    fn prepare(
        &self,
        id: &str,
        execution: &Execution,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
    ) -> Result<Prepared> {
        self.prepare_logged(id, execution, config, root, cancel, &|_| {})
    }
    fn prepare_logged(
        &self,
        id: &str,
        execution: &Execution,
        config: &Snapshot,
        root: &Path,
        cancel: &Cancellation,
        sink: &crate::logging::Sink<'_>,
    ) -> Result<Prepared> {
        let profile_channel = format!("profile:{}", execution.profile);
        let emit = |level: &str, stage: &str, message: &str| {
            let channel = if matches!(stage, "core" | "resources" | "hot_update") {
                "daemon"
            } else {
                &profile_channel
            };
            sink(crate::logging::record(channel, level, stage, message))
        };
        emit("info", "emulator", "正在验证模拟器与 Android 就绪状态。");
        let mut stage = "emulator";
        let result = (|| -> Result<Prepared> {
            let settings = &config.config;
            let profile = settings
                .profiles
                .iter()
                .find(|p| p.name == execution.profile && p.enabled)
                .ok_or("profile unavailable")?;
            let emulator = execution
                .emulator
                .as_deref()
                .unwrap_or_else(|| profile.emulator_name());
            let device = open_device_provider(settings)?;
            let ready = device.wait_ready(
                emulator,
                cancel,
                Duration::from_secs(180),
                Duration::from_secs(2),
            )?;
            emit("info", "emulator", "模拟器检查通过，正在准备公共资源。");
            stage = "resources";
            let source = PublicHttp::new()?;
            let transport = crate::production::SnapshotHttp::preparation(&source, cancel);
            let http = crate::logging::ProgressHttp {
                quiet_small: false,
                inner: &transport,
                sink,
            };
            let env = crate::production::environment_logged(
                config,
                &http,
                &WorkerProbe {
                    executable: self.executable.clone(),
                    runner: NativeRunner,
                },
                cancel,
                &|| self.now(),
                &|phase, msg| emit("info", phase, msg),
            )?;
            stage = "preparation";
            let mut tasks = execution.tasks.clone();
            for task in &mut tasks {
                rewrite(&mut task.params, &root.join("attachments"))?;
            }
            let resources = vec![
                env.base_resource
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| env.base_resource.clone()),
                env.navigation_root.clone(),
            ];
            let spec = RunSpec {
                attempt_id: id.into(),
                library: env.library,
                expected_core_version: env.core_version,
                resources,
                work_dir: root.join("work"),
                callbacks: root.join("work/callbacks.jsonl"),
                transport: ready.transport,
                adb: settings.maa_core.adb_path.clone().unwrap_or(ready.adb),
                address: ready.address,
                touch_mode: settings.maa_core.touch_mode.clone(),
                client_type: "Official".into(),
                tasks,
                core: Default::default(),
                ocr: settings.maa_core.ocr.clone(),
                instance_options: BTreeMap::new(),
                execution_timeout_seconds: execution.execution_timeout,
            };
            spec.validate()?;
            let dependencies = env
                .pins
                .iter()
                .map(|pin| Dependency {
                    root: env.snapshots_root.clone(),
                    id: pin.snapshot.id.clone(),
                })
                .collect();
            let pins = env.pins;
            Ok(Prepared {
                binding: Binding {
                    activity_lifetimes: vec![],
                    profile: profile.name.clone(),
                    emulator_name: emulator.into(),
                    dependencies,
                    business_manifest: vec![],
                    activity_scope: vec![],
                    diagnostics: vec![],
                    asset_dependencies: vec![],
                    executor_request: None,
                    spec: Some(spec),
                },
                pins,
                asset_pins: vec![],
                initial_report: None,
            })
        })();
        match &result {
            Ok(_) => (),
            Err(error) => {
                let safe = crate::logging::safe_failure(error.as_ref());
                sink(crate::logging::record(
                    &profile_channel,
                    "error",
                    stage,
                    &format!("准备阶段失败。{safe}"),
                ));
                if matches!(stage, "core" | "resources" | "hot_update") {
                    sink(crate::logging::record(
                        "daemon",
                        "error",
                        stage,
                        &format!("公共资源或运行环境准备失败。{safe}"),
                    ));
                }
            }
        }
        result
    }
    fn start(&self, prepared: &Prepared, root: &Path) -> Result<Box<dyn ManagedWorker>> {
        if prepared.binding.executor_request.is_some() {
            return self.start_daily(prepared, root);
        }
        Ok(Box::new(Worker::spawn(
            &self.executable,
            prepared.spec()?,
            &root.join("worker"),
        )?))
    }
    fn emulators(&self, config: &Snapshot) -> Result<serde_json::Value> {
        let device = open_device_provider(&config.config)?;
        Ok(serde_json::to_value(device.list_instances()?)?)
    }
}
