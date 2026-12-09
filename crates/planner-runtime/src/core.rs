//! Disposable worker-local MaaCore C ABI. Raw callbacks are evidence, never business completion.
use crate::cancellation::Cancellation;
use crate::{Error, Result, mumu::SessionProbe};
use planner_core::config::{CoreParameters, Ocr};
pub use planner_core::maa_task::Task;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString, c_char, c_void},
    fs::{File, OpenOptions},
    io::Write,
    mem::ManuallyDrop,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CoreCapabilities {
    pub patched_core: bool,
}

impl CoreCapabilities {
    pub fn from_version(version: &str) -> Self {
        Self {
            patched_core: version.contains("+patches."),
        }
    }

    pub fn originium_shard_recipe(self) -> bool {
        self.patched_core
    }

    pub fn structured_event_shop(self) -> bool {
        self.patched_core
    }

    pub fn structured_fight_callbacks(self) -> bool {
        self.patched_core
    }

    pub fn sidestory_reopen_batch(self) -> bool {
        self.patched_core
    }

    pub fn copilot_auto_restart(self) -> bool {
        self.patched_core
    }

    pub fn copilot_battle_result(self) -> bool {
        self.patched_core
    }

    pub fn sss_formation(self) -> bool {
        self.patched_core
    }

    pub fn is_requirement_failure(reason: &str) -> bool {
        reason.starts_with("core_patch_required:")
    }

    fn missing_patch(self, task: &Task) -> Option<&'static str> {
        match task.name.as_str() {
            "Infrast"
                if !self.originium_shard_recipe()
                    && task.params["originium_shard_recipe"]
                        .as_str()
                        .is_some_and(|recipe| !recipe.is_empty()) =>
            {
                Some("core_patch_required:originium_shard_recipe")
            }
            "Fight"
                if !self.structured_fight_callbacks()
                    && task.params["stone"].as_u64().is_some_and(|stone| stone > 0) =>
            {
                Some("core_patch_required:use_stone")
            }
            "Fight"
                if !self.sidestory_reopen_batch()
                    && task.params["stage"]
                        .as_str()
                        .is_some_and(|stage| stage.starts_with("SSReopen-")) =>
            {
                Some("core_patch_required:sidestory_reopen_stage_limit")
            }
            "Copilot" if !self.copilot_auto_restart() && task.params["auto_restart"] == true => {
                Some("core_patch_required:copilot_auto_restart")
            }
            "Copilot"
                if !self.copilot_battle_result() && task.params["wait_for_result"] == true =>
            {
                Some("core_patch_required:copilot_battle_result")
            }
            "SSSCopilot" if !self.sss_formation() && task.params["formation"] == true => {
                Some("core_patch_required:sss_formation")
            }
            "Custom" if !self.structured_event_shop() && is_event_shop_entry(&task.params) => {
                Some("core_patch_required:event_shop_result")
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSpec {
    pub attempt_id: String,
    pub library: PathBuf,
    pub expected_core_version: String,
    pub resources: Vec<PathBuf>,
    pub work_dir: PathBuf,
    pub callbacks: PathBuf,
    pub transport: crate::device::CoreTransport,
    pub adb: PathBuf,
    pub address: String,
    pub touch_mode: String,
    pub client_type: String,
    pub tasks: Vec<Task>,
    #[serde(default, skip_serializing_if = "CoreParameters::is_empty")]
    pub core: CoreParameters,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ocr: Option<Ocr>,
    #[serde(default)]
    pub instance_options: BTreeMap<i32, String>,
    pub execution_timeout_seconds: u64,
}
impl RunSpec {
    pub fn device_key(&self) -> String {
        self.transport.device_key(&self.address)
    }

    pub fn same_device(&self, other: &Self) -> bool {
        self.transport
            .same_device(&self.address, &other.transport, &other.address)
    }

    pub fn core_capabilities(&self) -> CoreCapabilities {
        CoreCapabilities::from_version(&self.expected_core_version)
    }

    pub fn missing_core_patch(&self, task: &Task) -> Result<Option<&'static str>> {
        let capabilities = self.core_capabilities();
        if capabilities.patched_core {
            return Ok(None);
        }
        let configured = self.configured_task(task)?;
        Ok(capabilities.missing_patch(&configured))
    }

    fn configured_task<'a>(&self, task: &'a Task) -> Result<Cow<'a, Task>> {
        task.validate().map_err(|msg| Error::Invalid(msg.into()))?;
        let Some(fields) = self.core.for_task(&task.name).filter(|p| !p.is_empty()) else {
            return Ok(Cow::Borrowed(task));
        };
        let mut configured = task.clone();
        configured
            .params
            .as_object_mut()
            .ok_or_else(|| Error::Invalid("Core task requires object params".into()))?
            .extend(fields.clone());
        Ok(Cow::Owned(configured))
    }

    pub fn validate(&self) -> Result<()> {
        if self.attempt_id.trim().is_empty()
            || self.expected_core_version.is_empty()
            || self.execution_timeout_seconds == 0
            || self.tasks.is_empty()
        {
            return Err(Error::Invalid(
                "worker requires identity, expected version, timeout and tasks".into(),
            ));
        }
        self.transport.validate()?;
        for path in [&self.library, &self.work_dir, &self.callbacks, &self.adb]
            .into_iter()
            .chain(self.resources.iter())
        {
            if !path.is_absolute() {
                return Err(Error::Invalid("worker paths must be absolute".into()));
            }
        }
        if self.resources.is_empty()
            || self.resources.iter().any(|p| self.work_dir.starts_with(p))
            || self
                .library
                .parent()
                .is_some_and(|p| self.work_dir.starts_with(p))
        {
            return Err(Error::Invalid(
                "private work directory must be outside shared dependencies".into(),
            ));
        }
        if self.callbacks.parent() != Some(self.work_dir.as_path()) {
            return Err(Error::Invalid(
                "callbacks log must be inside private work directory".into(),
            ));
        }
        if self
            .instance_options
            .keys()
            .any(|key| ![2, 3, 4, 6].contains(key))
        {
            return Err(Error::Invalid(
                "unsupported Core option; kill_adb_on_exit is prohibited".into(),
            ));
        }
        if let Some(Ocr::Gpu(adapter)) = &self.ocr {
            adapter.validate().map_err(|e| Error::Invalid(e.into()))?;
        }
        for task in &self.tasks {
            task.validate().map_err(|msg| Error::Invalid(msg.into()))?;
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportOutcome {
    ChainsCompleted,
    CoreError,
    Cancelled,
    TimedOut,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub attempt_id: String,
    pub outcome: TransportOutcome,
    pub task_ids: Vec<i32>,
    pub callbacks: PathBuf,
    pub callback_count: u64,
    pub enhanced_screenshot: bool,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct CallbackEvent {
    pub message: i32,
    pub payload: Value,
    pub received_at_ms: u128,
}
pub fn process_task_name(payload: &Value) -> Option<&str> {
    let details = &payload["details"];
    details["full_task"]
        .as_str()
        .or_else(|| details["task"].as_str())
}

pub fn is_event_shop_entry(params: &Value) -> bool {
    params["task_names"]
        .as_array()
        .is_some_and(|names| names.iter().any(|name| name == "SS@Store@Begin"))
}

/// Core may report a Fight stop or start a non-StartUp offline dialog.
pub fn is_game_disconnect(message: i32, payload: &Value) -> bool {
    if message == 20003 && payload["taskchain"] == "Fight" && payload["what"] == "FightStopped" {
        return payload["details"]["reason"] == "offline";
    }
    message == 20001
        && payload["subtask"] == "ProcessTask"
        && payload["taskchain"]
            .as_str()
            .is_some_and(|chain| !chain.is_empty() && chain != "StartUp")
        && process_task_name(payload).is_some_and(|name| {
            matches!(
                name.rsplit('@').next(),
                Some("OfflineConfirm" | "OfflineConfirmAfterBattle")
            )
        })
}
pub fn is_adb_disconnect(message: i32, payload: &Value) -> bool {
    message == 2 && payload["what"] == "Disconnect"
}
fn startup_milestone(message: i32, payload: &Value) -> u8 {
    if payload["taskchain"] != "StartUp" {
        return 0;
    }
    if message == 20003 && payload["what"] == "StartUpStage" {
        return match payload["details"]["stage"].as_str() {
            Some("start_game") => 2,
            Some("account_switch") => 3,
            Some("login_navigation") => 4,
            Some("restart_game") => 5,
            _ => 0,
        };
    }
    if message != 20002 || payload["subtask"] != "ProcessTask" {
        return 0;
    }
    let Some(node) = process_task_name(payload) else {
        return 0;
    };
    match node.rsplit('@').next().unwrap_or(node) {
        "StartUpBegin" => 1,
        "GameStartUpdateOCR" | "GameStartCheckResourceOCR" => 2,
        "GameStart" => 3,
        "StartToWakeUp" | "StartToWakeUpOCR" | "StartLoginBServer" => 4,
        "StartUpConnectingFlag" => 5,
        "StartUp" | "StartAtHome" | "Home" | "ToggleSettingsMenu" | "StartWithSanity" => 6,
        _ => 0,
    }
}
pub struct CallbackSink {
    file: Mutex<File>,
    enhanced: AtomicBool,
    error: AtomicBool,
    disconnected: AtomicBool,
    count: AtomicU64,
    startup_progress: AtomicU8,
    shop_checkpoint: Mutex<Option<Instant>>,
    shop_task: std::sync::atomic::AtomicI32,
    failure: Mutex<Option<String>>,
    terminals: Mutex<BTreeSet<(i32, String)>>,
    armed_tasks: Mutex<BTreeMap<i32, String>>,
    callback_ready: crossbeam_channel::Sender<()>,
    callbacks: crossbeam_channel::Receiver<()>,
}
impl CallbackSink {
    pub fn create(path: &Path) -> Result<Self> {
        let (callback_ready, callbacks) = crossbeam_channel::bounded(1);
        Ok(Self {
            file: Mutex::new(OpenOptions::new().create_new(true).write(true).open(path)?),
            enhanced: AtomicBool::new(false),
            error: AtomicBool::new(false),
            disconnected: AtomicBool::new(false),
            count: AtomicU64::new(0),
            startup_progress: AtomicU8::new(0),
            shop_checkpoint: Mutex::new(None),
            shop_task: std::sync::atomic::AtomicI32::new(0),
            failure: Mutex::new(None),
            terminals: Mutex::new(BTreeSet::new()),
            armed_tasks: Mutex::new(BTreeMap::new()),
            callback_ready,
            callbacks,
        })
    }
    pub fn consume(&self, message: i32, raw: &[u8]) -> Result<()> {
        let payload: Value = serde_json::from_slice(raw)?;
        if !payload.is_object() {
            return Err(Error::Invalid("Core callback must be object".into()));
        }
        let event = CallbackEvent {
            message,
            payload,
            received_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| Error::Runtime("system clock predates epoch".into()))?
                .as_millis(),
        };
        let mut bytes = serde_json::to_vec(&event)?;
        bytes.push(b'\n');
        self.file
            .lock()
            .map_err(|_| Error::Runtime("callback log lock poisoned".into()))?
            .write_all(&bytes)?;
        self.count.fetch_add(1, Ordering::Release);
        if message == 20002
            && self.shop_task.load(Ordering::Acquire) > 0
            && event.payload["taskid"].as_i64()
                == Some(i64::from(self.shop_task.load(Ordering::Acquire)))
            && event.payload["subtask"] == "ProcessTask"
            && process_task_name(&event.payload).is_some_and(|node| {
                matches!(
                    node.rsplit('@').next(),
                    Some("PurchasedConfirm" | "RecruitSkipped")
                )
            })
        {
            *self
                .shop_checkpoint
                .lock()
                .map_err(|_| Error::Runtime("shop checkpoint lock poisoned".into()))? =
                Some(Instant::now());
        }
        let milestone = startup_milestone(message, &event.payload);
        if milestone > 0 {
            self.startup_progress
                .fetch_max(milestone, Ordering::Release);
        }
        if message == 2
            && event.payload.get("what").and_then(Value::as_str) == Some("FastestWayToScreencap")
        {
            self.enhanced.store(
                event
                    .payload
                    .pointer("/details/method")
                    .and_then(Value::as_str)
                    == Some("MumuExtras"),
                Ordering::Release,
            );
        }
        if [0, 1, 10000].contains(&message) {
            self.error.store(true, Ordering::Release);
        }
        if [0, 1].contains(&message)
            || is_adb_disconnect(message, &event.payload)
            || is_game_disconnect(message, &event.payload)
        {
            self.disconnected.store(true, Ordering::Release);
        }
        if matches!(message, 10000 | 10002 | 10004)
            && let Some(id) = event.payload["taskid"]
                .as_i64()
                .and_then(|id| i32::try_from(id).ok())
                .filter(|id| *id > 0)
            && let Some(chain) = event.payload["taskchain"]
                .as_str()
                .filter(|chain| !chain.is_empty())
        {
            let armed = self
                .armed_tasks
                .lock()
                .map_err(|_| Error::Runtime("task identity lock poisoned".into()))?;
            if armed.get(&id).is_some_and(|expected| expected == chain) {
                let mut terminals = self
                    .terminals
                    .lock()
                    .map_err(|_| Error::Runtime("terminal callback lock poisoned".into()))?;
                if terminals.len() >= 100000 && !terminals.contains(&(id, chain.into())) {
                    return Err(Error::Runtime("terminal callback budget exhausted".into()));
                }
                terminals.insert((id, chain.into()));
            }
        }
        let _ = self.callback_ready.try_send(());
        Ok(())
    }
    fn shop_may_yield(&self, cancel: &Cancellation) -> Result<bool> {
        let Some(requested) = cancel.yield_requested_at() else {
            return Ok(false);
        };
        Ok(self
            .shop_checkpoint
            .lock()
            .map_err(|_| Error::Runtime("shop checkpoint lock poisoned".into()))?
            .is_some_and(|receipt| receipt >= requested))
    }
    fn arm_task(&self, id: i32, chain: &str) -> Result<()> {
        if id <= 0 || chain.is_empty() {
            return Err(Error::Invalid("invalid appended task identity".into()));
        }
        let mut armed = self
            .armed_tasks
            .lock()
            .map_err(|_| Error::Runtime("task identity lock poisoned".into()))?;
        if armed.len() >= 100000 || armed.contains_key(&id) {
            return Err(Error::Runtime(
                "duplicate task identity or task budget exceeded".into(),
            ));
        }
        armed.insert(id, chain.into());
        Ok(())
    }
    fn wait_update(&self, cancel: &Cancellation, deadline: Instant) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        crossbeam_channel::select! {
            recv(self.callbacks) -> _ => {},
            recv(cancel.signal()) -> _ => {},
            default(remaining) => {},
        }
    }

    fn terminal_observed(&self, key: &(i32, String)) -> Result<bool> {
        Ok(self
            .terminals
            .lock()
            .map_err(|_| Error::Runtime("terminal callback lock poisoned".into()))?
            .contains(key))
    }

    // Core can emit a bound terminal callback before clearing AsstRunning and
    // does not send another callback when it clears the flag. Query idle only
    // after observing terminal evidence, or when awakened for another reason.
    fn task_pending(
        &self,
        running: bool,
        key: &(i32, String),
        deadline: Instant,
        stopped_deadline: &mut Option<Instant>,
    ) -> Result<Option<Instant>> {
        let terminal = self.terminal_observed(key)?;
        if !running && terminal {
            return Ok(None);
        }
        let now = Instant::now();
        if !running {
            let stopped = *stopped_deadline.get_or_insert(now + Duration::from_secs(30));
            if stopped <= now {
                return Err(Error::Runtime(
                    "Core stopped without matching terminal callback within budget".into(),
                ));
            }
            return Ok(Some(deadline.min(stopped)));
        }
        if terminal {
            return Ok(Some(deadline.min(now + Duration::from_millis(100))));
        }
        Ok(Some(deadline))
    }

    fn check(&self) -> Result<()> {
        if let Some(error) = self
            .failure
            .lock()
            .map_err(|_| Error::Runtime("callback failure lock poisoned".into()))?
            .as_ref()
        {
            return Err(Error::Runtime(format!(
                "Core callback capture failed: {error}"
            )));
        }
        Ok(())
    }
    fn sync(&self) -> Result<()> {
        self.file
            .lock()
            .map_err(|_| Error::Runtime("callback log lock poisoned".into()))?
            .sync_all()?;
        self.check()
    }
}
unsafe extern "C" fn callback(message: i32, details: *const c_char, context: *mut c_void) {
    if context.is_null() {
        return;
    }
    // Core contract guarantees callback lifetime ends before AsstDestroy returns.
    let sink = unsafe { &*(context as *const CallbackSink) };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if details.is_null() {
            return Err(Error::Invalid("null Core callback payload".into()));
        }
        sink.consume(message, unsafe { CStr::from_ptr(details) }.to_bytes())
    }));
    let error = match result {
        Ok(Ok(())) => return,
        Ok(Err(e)) => e.to_string(),
        Err(_) => "callback panicked".into(),
    };
    if let Ok(mut failure) = sink.failure.lock() {
        *failure = Some(error);
    }
    let _ = sink.callback_ready.try_send(());
}
#[path = "core_extensions.rs"]
mod extensions;
pub use extensions::{DynamicSession, StartupNotice};

pub trait CoreApi {
    fn version(&self) -> Result<String>;
    fn prepare(&mut self, spec: &RunSpec, sink: Arc<CallbackSink>) -> Result<()>;
    fn connect(&mut self, spec: &RunSpec) -> Result<()>;
    fn accepts_task(&mut self, _task: &Task) -> Result<bool> {
        Err(Error::Runtime("Core task validation unsupported".into()))
    }
    fn append(&mut self, task: &Task) -> Result<i32>;
    fn start(&mut self) -> Result<()>;
    fn running(&self) -> Result<bool>;
    fn stop(&mut self) -> Result<()>;
    fn load_resource(&mut self, _path: &Path) -> Result<()> {
        Err(Error::Runtime("Core dynamic resources unsupported".into()))
    }
    fn image_png(&self, _limit: usize) -> Result<Vec<u8>> {
        Err(Error::Runtime("Core image API unsupported".into()))
    }
}
pub fn execute(
    api: &mut dyn CoreApi,
    spec: &RunSpec,
    sessions: &dyn SessionProbe,
    cancel: &Cancellation,
) -> Result<RunReport> {
    execute_observed(api, spec, sessions, cancel, &mut |_| {})
}

pub fn execute_observed(
    api: &mut dyn CoreApi,
    spec: &RunSpec,
    sessions: &dyn SessionProbe,
    cancel: &Cancellation,
    task_changed: &mut dyn FnMut(Option<crate::worker::TaskKind>),
) -> Result<RunReport> {
    execute_with_session(api, spec, Some(sessions), cancel, task_changed)
}

/// Execute one developer Custom graph with Core's ordinary ADB connection.
pub fn execute_adb_probe(spec: &RunSpec) -> Result<RunReport> {
    if !matches!(spec.tasks.as_slice(), [task] if task.name == "Custom") {
        return Err(Error::Invalid(
            "UI probe requires a single Custom task".into(),
        ));
    }
    let mut core = DynamicCore::load(&spec.library)?;
    let mut spec = spec.clone();
    spec.transport = crate::device::CoreTransport::adb_general();
    spec.expected_core_version = core.version()?;
    execute_with_session(&mut core, &spec, None, &Cancellation::new(), &mut |_| {})
}

fn execute_with_session(
    api: &mut dyn CoreApi,
    spec: &RunSpec,
    sessions: Option<&dyn SessionProbe>,
    cancel: &Cancellation,
    task_changed: &mut dyn FnMut(Option<crate::worker::TaskKind>),
) -> Result<RunReport> {
    spec.validate()?;
    if api.version()?.trim_start_matches('v') != spec.expected_core_version.trim_start_matches('v')
    {
        return Err(Error::Invalid(
            "Core version differs from admitted snapshot".into(),
        ));
    }
    std::fs::create_dir_all(&spec.work_dir)?;
    let sink = Arc::new(CallbackSink::create(&spec.callbacks)?);
    // Keep sink alive until the API instance is destroyed by the worker. DynamicCore owns callback data.
    if let Err(error) = api.prepare(spec, sink.clone()) {
        let _ = api.stop();
        return Err(error);
    }
    let result = (|| {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if let Some(sessions) = sessions {
            spec.transport.verify_session(sessions)?;
        }
        api.connect(spec)?;
        if sessions.is_some() && spec.transport.requires_enhanced_screenshot() {
            let connect_deadline = Instant::now() + Duration::from_secs(5);
            while !sink.enhanced.load(Ordering::Acquire) {
                sink.check()?;
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if sink.disconnected.load(Ordering::Acquire) || Instant::now() >= connect_deadline {
                    return Err(Error::Runtime(
                        "MuMu enhanced screenshot not confirmed; refusing ordinary screenshot fallback"
                            .into(),
                    ));
                }
                sink.wait_update(cancel, connect_deadline);
            }
        }
        if sink.error.load(Ordering::Acquire) {
            return Err(Error::Runtime("Core connection reported an error".into()));
        }
        let mut task_ids = Vec::new();
        let mut outcome = TransportOutcome::ChainsCompleted;
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(spec.execution_timeout_seconds))
            .ok_or_else(|| Error::Invalid("execution timeout exceeds clock range".into()))?;
        for task in &spec.tasks {
            if let Some(sessions) = sessions {
                spec.transport.verify_session(sessions)?;
            }
            if cancel.is_cancelled() {
                outcome = TransportOutcome::Cancelled;
                break;
            }
            if sink.disconnected.load(Ordering::Acquire) {
                outcome = TransportOutcome::CoreError;
                break;
            }
            let task = spec.configured_task(task)?;
            if let Some(reason) = spec.core_capabilities().missing_patch(&task) {
                return Err(Error::Invalid(reason.into()));
            }
            task_ids.push(api.append(&task)?);
            sink.arm_task(*task_ids.last().unwrap(), &task.name)?;
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            api.start()?;
            task_changed(Some(crate::worker::TaskKind::from_core(&task.name)));
            let key = (*task_ids.last().unwrap(), task.name.clone());
            let mut stopped_deadline = None;
            loop {
                sink.check()?;
                let running = api.running()?;
                if cancel.is_cancelled() {
                    outcome = TransportOutcome::Cancelled;
                    break;
                }
                if Instant::now() >= deadline {
                    if !running && !sink.terminal_observed(&key)? {
                        return Err(Error::Runtime(
                            "execution timed out before terminal callback".into(),
                        ));
                    }
                    outcome = TransportOutcome::TimedOut;
                    break;
                }
                if sink.disconnected.load(Ordering::Acquire) {
                    outcome = TransportOutcome::CoreError;
                    break;
                }
                let Some(next) =
                    sink.task_pending(running, &key, deadline, &mut stopped_deadline)?
                else {
                    break;
                };
                sink.wait_update(cancel, next);
            }
            task_changed(None);
            if !matches!(outcome, TransportOutcome::ChainsCompleted) {
                break;
            }

            // Independent errors stay in the callback log; later independent tasks still run.
        }
        if sink.error.load(Ordering::Acquire)
            && matches!(outcome, TransportOutcome::ChainsCompleted)
        {
            outcome = TransportOutcome::CoreError;
        }
        Ok(RunReport {
            attempt_id: spec.attempt_id.clone(),
            outcome,
            task_ids,
            callbacks: spec.callbacks.clone(),
            callback_count: sink.count.load(Ordering::Acquire),
            enhanced_screenshot: sink.enhanced.load(Ordering::Acquire),
        })
    })();
    // The trait contract requires stop to quiesce callbacks before this function returns.
    let stopped = api.stop();
    sink.sync()?;
    stopped?;
    result.map(|mut report| {
        report.callback_count = sink.count.load(Ordering::Acquire);
        report.enhanced_screenshot = sink.enhanced.load(Ordering::Acquire);
        if (sink.error.load(Ordering::Acquire) || sink.disconnected.load(Ordering::Acquire))
            && matches!(report.outcome, TransportOutcome::ChainsCompleted)
        {
            report.outcome = TransportOutcome::CoreError;
        }
        report
    })
}
type Handle = *mut c_void;
type Callback = unsafe extern "C" fn(i32, *const c_char, *mut c_void);
struct Functions {
    version: unsafe extern "C" fn() -> *const c_char,
    user_dir: unsafe extern "C" fn(*const c_char) -> u8,
    resource: unsafe extern "C" fn(*const c_char) -> u8,
    static_option: unsafe extern "C" fn(i32, *const c_char) -> u8,
    create: unsafe extern "C" fn(Callback, *mut c_void) -> Handle,
    create_unconnected: unsafe extern "C" fn() -> Handle,
    destroy: unsafe extern "C" fn(Handle),
    extras: unsafe extern "C" fn(*const c_char, *const c_char),
    instance_option: unsafe extern "C" fn(Handle, i32, *const c_char) -> u8,
    connect: unsafe extern "C" fn(Handle, *const c_char, *const c_char, *const c_char) -> u8,
    append: unsafe extern "C" fn(Handle, *const c_char, *const c_char) -> i32,
    start: unsafe extern "C" fn(Handle) -> u8,
    stop: unsafe extern "C" fn(Handle) -> u8,
    running: unsafe extern "C" fn(Handle) -> u8,
}
pub struct DynamicCore {
    // MaaCore OCR can block during FreeLibrary after the instance is destroyed.
    // This adapter is worker-local: retain the module until OS process exit,
    // while stop/Drop still destroy the instance and quiesce its callbacks.
    _library: ManuallyDrop<libloading::Library>,
    functions: Functions,
    handle: Handle,
    sink: Option<Arc<CallbackSink>>,
}
fn text(value: &str) -> Result<CString> {
    CString::new(value).map_err(|_| Error::Invalid("NUL in Core string".into()))
}
fn path_text(path: &Path) -> Result<CString> {
    text(
        path.to_str()
            .ok_or_else(|| Error::Invalid("non-UTF8 Core path".into()))?,
    )
}
fn accepted(value: u8, action: &str) -> Result<()> {
    if value == 0 {
        Err(Error::Runtime(format!("Core {action} failed")))
    } else {
        Ok(())
    }
}
impl DynamicCore {
    #[cfg(windows)]
    pub fn load(path: &Path) -> Result<Self> {
        crate::require_windows()?;
        if !path.is_absolute() {
            return Err(Error::Invalid("Core DLL path must be absolute".into()));
        }
        // LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR does not normalize mixed '/' and
        // '\\' paths consistently. Validate the original tree before resolving
        // its native, absolute spelling; canonicalization must not hide links.
        crate::cache::reject_reparse(path)?;
        let path = std::fs::canonicalize(path)?;
        let library: libloading::Library = unsafe {
            libloading::os::windows::Library::load_with_flags(&path, 0x00000100 | 0x00001000)
        }
        .map_err(|e| Error::Runtime(e.to_string()))?
        .into();
        unsafe {
            macro_rules! symbol {
                ($name:literal) => {
                    *library
                        .get(concat!($name, "\0").as_bytes())
                        .map_err(|e| Error::Runtime(format!("missing Core C API {}: {e}", $name)))?
                };
            }
            let functions = Functions {
                version: symbol!("AsstGetVersion"),
                user_dir: symbol!("AsstSetUserDir"),
                resource: symbol!("AsstLoadResource"),
                static_option: symbol!("AsstSetStaticOption"),
                create: symbol!("AsstCreateEx"),
                create_unconnected: symbol!("AsstCreate"),
                destroy: symbol!("AsstDestroy"),
                extras: symbol!("AsstSetConnectionExtras"),
                instance_option: symbol!("AsstSetInstanceOption"),
                connect: symbol!("AsstConnect"),
                append: symbol!("AsstAppendTask"),
                start: symbol!("AsstStart"),
                stop: symbol!("AsstStop"),
                running: symbol!("AsstRunning"),
            };
            Ok(Self {
                _library: ManuallyDrop::new(library),
                functions,
                handle: std::ptr::null_mut(),
                sink: None,
            })
        }
    }

    #[cfg(not(windows))]
    pub fn load(_path: &Path) -> Result<Self> {
        crate::require_windows()?;
        Err(Error::Invalid("native Windows Core only".into()))
    }
}
impl CoreApi for DynamicCore {
    fn load_resource(&mut self, path: &Path) -> Result<()> {
        if self.handle.is_null() || self.running()? {
            return Err(Error::Invalid(
                "resource load requires an idle live session".into(),
            ));
        }
        crate::cache::reject_reparse(path)?;
        unsafe {
            accepted(
                (self.functions.resource)(path_text(path)?.as_ptr()),
                "dynamic resource",
            )
        }
    }
    fn image_png(&self, limit: usize) -> Result<Vec<u8>> {
        if self.handle.is_null() || limit == 0 || limit > 32 * 1024 * 1024 {
            return Err(Error::Invalid(
                "invalid image request or absent session".into(),
            ));
        }
        // MaaCore AsstCaller.h: AsstSize is uint64_t; null-size sentinel is UINT64_MAX.
        let image: libloading::Symbol<unsafe extern "C" fn(Handle, *mut c_void, u64) -> u64> =
            unsafe { self._library.get(b"AsstGetImage\0") }
                .map_err(|e| Error::Runtime(format!("missing Core image API: {e}")))?;
        let mut bytes = vec![0; limit];
        let size = unsafe { image(self.handle, bytes.as_mut_ptr().cast(), limit as u64) };
        if size == 0 || size > limit as u64 {
            return Err(Error::Runtime(
                "Core image unavailable or exceeds byte budget".into(),
            ));
        }
        bytes.truncate(size as usize);
        Ok(bytes)
    }
    fn version(&self) -> Result<String> {
        let ptr = unsafe { (self.functions.version)() };
        if ptr.is_null() {
            return Err(Error::Runtime("Core version is null".into()));
        }
        Ok(unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .map_err(|_| Error::Invalid("Core version is not UTF8".into()))?
            .into())
    }
    fn prepare(&mut self, spec: &RunSpec, sink: Arc<CallbackSink>) -> Result<()> {
        if !self.handle.is_null() {
            return Err(Error::Invalid("Core instance is already prepared".into()));
        }
        unsafe {
            accepted(
                (self.functions.user_dir)(path_text(&spec.work_dir)?.as_ptr()),
                "private user directory",
            )?;
            match &spec.ocr {
                None | Some(Ocr::Auto {}) => {}
                Some(Ocr::Cpu {}) => {
                    accepted((self.functions.static_option)(1, c"1".as_ptr()), "CPU OCR")?;
                }
                Some(Ocr::Gpu(adapter)) => {
                    let selector = crate::gpu::core_selector(adapter, &spec.expected_core_version)?;
                    accepted(
                        (self.functions.static_option)(2, text(&selector)?.as_ptr()),
                        "GPU OCR adapter",
                    )?;
                }
            }
            for resource in &spec.resources {
                accepted(
                    (self.functions.resource)(path_text(resource)?.as_ptr()),
                    "load resource",
                )?;
            }
            self.sink = Some(sink);
            self.handle = (self.functions.create)(
                callback,
                Arc::as_ptr(self.sink.as_ref().unwrap()) as *mut c_void,
            );
            if self.handle.is_null() {
                return Err(Error::Runtime("Core create instance failed".into()));
            }
            let mut options = spec.instance_options.clone();
            options
                .entry(2)
                .or_insert_with(|| match spec.touch_mode.as_str() {
                    "MiniTouch" | "MaaTouch" | "Adb" => spec.touch_mode.to_lowercase(),
                    _ => spec.touch_mode.clone(),
                });
            options.insert(5, "0".into());
            options.entry(6).or_insert_with(|| spec.client_type.clone());
            let enhanced_touch = options.get(&2).is_some_and(|v| v == "MumuExtras");
            for (key, value) in options {
                accepted(
                    (self.functions.instance_option)(self.handle, key, text(&value)?.as_ptr()),
                    "instance option",
                )?;
            }
            if let Some((key, extras)) = spec
                .transport
                .core_connection_extras(&spec.client_type, enhanced_touch)?
            {
                (self.functions.extras)(text(key)?.as_ptr(), text(&extras)?.as_ptr());
            }
        }
        Ok(())
    }
    fn connect(&mut self, spec: &RunSpec) -> Result<()> {
        let preset_name = spec.transport.core_config_name();
        let preset = text(preset_name)?;
        let description = format!("connect {preset_name}");
        unsafe {
            accepted(
                (self.functions.connect)(
                    self.handle,
                    path_text(&spec.adb)?.as_ptr(),
                    text(&spec.address)?.as_ptr(),
                    preset.as_ptr(),
                ),
                &description,
            )
        }
    }
    fn accepts_task(&mut self, task: &Task) -> Result<bool> {
        let name = text(&task.name)?;
        let params = text(&serde_json::to_string(&task.params)?)?;
        // Ask the loaded Core parser without adding a task to the connected instance's queue.
        unsafe {
            let probe = (self.functions.create_unconnected)();
            if probe.is_null() {
                return Err(Error::Runtime(
                    "Core validation instance creation failed".into(),
                ));
            }
            let id = (self.functions.append)(probe, name.as_ptr(), params.as_ptr());
            (self.functions.destroy)(probe);
            Ok(id > 0)
        }
    }
    fn append(&mut self, task: &Task) -> Result<i32> {
        let id = unsafe {
            (self.functions.append)(
                self.handle,
                text(&task.name)?.as_ptr(),
                text(&serde_json::to_string(&task.params)?)?.as_ptr(),
            )
        };
        if id <= 0 {
            return Err(Error::Runtime("Core append task failed".into()));
        }
        Ok(id)
    }
    fn start(&mut self) -> Result<()> {
        unsafe { accepted((self.functions.start)(self.handle), "start") }
    }
    fn running(&self) -> Result<bool> {
        Ok(unsafe { (self.functions.running)(self.handle) } != 0)
    }
    fn stop(&mut self) -> Result<()> {
        if !self.handle.is_null() {
            let result = unsafe {
                let stopped = (self.functions.stop)(self.handle);
                (self.functions.destroy)(self.handle);
                accepted(stopped, "stop")
            };
            self.handle = std::ptr::null_mut();
            self.sink.take();
            return result;
        }
        Ok(())
    }
}
impl Drop for DynamicCore {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.functions.stop)(self.handle);
                (self.functions.destroy)(self.handle);
            }
            self.handle = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sss_formation_requires_patched_core() {
        let task = Task {
            name: "SSSCopilot".into(),
            params: json!({
                "filename": "sss.json",
                "formation": true,
                "formation_opers": [{"name": "银灰", "skill": 3}]
            }),
        };
        let upstream = CoreCapabilities::from_version("v6.23.3");
        assert!(!upstream.sss_formation());
        assert_eq!(
            upstream.missing_patch(&task),
            Some("core_patch_required:sss_formation")
        );

        let patched = CoreCapabilities::from_version("v6.23.3+patches.9");
        assert!(patched.sss_formation());
        assert_eq!(patched.missing_patch(&task), None);
    }
}
