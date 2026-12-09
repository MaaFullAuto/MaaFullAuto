//! Daemon-owned delivery of the ordinary live alert stream.
mod serverchan;
mod wecom;

use crate::actor::Message;
use crate::protocol::{self, ApiError, Code, Reply};
use planner_core::state::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc::SyncSender},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

pub use wecom::Command;

const SETTINGS_FILE: &str = "integrations.json";
const ALERT_LIFETIME: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    revision: String,
    serverchan: serverchan::Settings,
    wecom: wecom::Settings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            revision: crate::random_id(),
            serverchan: Default::default(),
            wecom: Default::default(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    expected_revision: String,
    serverchan: Option<serverchan::Edit>,
    wecom: Option<wecom::Edit>,
}

pub(crate) struct Clients {
    path: PathBuf,
    settings: Settings,
    settings_error: bool,
    actor: SyncSender<Message>,
    serverchan: BTreeMap<String, Worker>,
    wecom: Option<Worker>,
    wecom_generation: String,
}

impl Clients {
    pub(crate) fn open(state_dir: &Path, actor: SyncSender<Message>) -> Self {
        let path = state_dir.join(SETTINGS_FILE);
        let settings = (|| -> crate::Result<Settings> {
            if !path.try_exists()? {
                return Ok(Settings::default());
            }
            planner_runtime::cache::reject_reparse(&path)?;
            #[cfg(windows)]
            crate::security::protect(&path)?;
            let mut source = Vec::new();
            fs::File::open(&path)?
                .take(256 * 1024)
                .read_to_end(&mut source)?;
            let settings: Settings = serde_json::from_slice(&source)?;
            settings
                .serverchan
                .validate()
                .map_err(|error| error.message)?;
            settings.wecom.validate().map_err(|error| error.message)?;
            Ok(settings)
        })();
        let settings_error = settings.is_err();
        if settings_error {
            eprintln!("内置客户端配置无法读取或校验，已停止启动客户端。");
        }
        let mut clients = Self {
            path,
            settings: settings.unwrap_or_default(),
            settings_error,
            actor,
            serverchan: BTreeMap::new(),
            wecom: None,
            wecom_generation: String::new(),
        };
        clients.sync_serverchan_workers();
        clients.start_wecom();
        clients
    }

    pub(crate) fn summary(&self) -> Value {
        let serverchan = &self.settings.serverchan;
        let targets: Vec<_> = serverchan
            .send_keys
            .iter()
            .map(|key| {
                json!({
                    "mask": serverchan::mask(key),
                    "status": public_status(serverchan.enabled, self.serverchan.get(key)),
                })
            })
            .collect();
        let wecom = &self.settings.wecom;
        json!({
            "revision": self.settings.revision,
            "settings_error": self.settings_error,
            "serverchan": {
                "enabled": serverchan.enabled, "targets": targets
            },
            "wecom": {
                "enabled": wecom.enabled, "bot_id": wecom.bot_id,
                "secret_set": !wecom.secret.is_empty(), "admins": wecom.admins, "routes": wecom.routes,
                "status": public_status(wecom.enabled, self.wecom.as_ref())
            }
        })
    }

    pub(crate) fn save(&mut self, params: Value) -> Reply {
        let edit: Edit = protocol::parse(params)?;
        if edit.expected_revision != self.settings.revision {
            return Err(ApiError::new(
                Code::Conflict,
                "内置客户端设置已变更，请刷新后重试。",
            ));
        }
        let edit_serverchan = edit.serverchan.is_some();
        let edit_wecom = edit.wecom.is_some();
        if !edit_serverchan && !edit_wecom {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "请选择要更新的内置客户端。",
            ));
        }
        let settings = Settings {
            revision: crate::random_id(),
            serverchan: match edit.serverchan {
                Some(edit) => edit.apply(&self.settings.serverchan)?,
                None => self.settings.serverchan.clone(),
            },
            wecom: edit.wecom.map_or_else(
                || self.settings.wecom.clone(),
                |edit| edit.apply(&self.settings.wecom),
            ),
        };
        settings.serverchan.validate()?;
        settings.wecom.validate()?;
        let restart_wecom = edit_wecom
            && (settings.wecom != self.settings.wecom
                || self.wecom.as_ref().is_none_or(|worker| {
                    matches!(worker.state.connection(), "auth_failed" | "replaced")
                }));
        write_settings(&self.path, &settings)
            .map_err(|_| ApiError::new(Code::Unavailable, "无法保存内置客户端设置。"))?;
        self.settings = settings;
        self.settings_error = false;
        if edit_serverchan {
            self.sync_serverchan_workers();
        }
        if restart_wecom {
            self.start_wecom();
        }
        Ok(self.summary())
    }

    fn sync_serverchan_workers(&mut self) {
        let settings = &self.settings.serverchan;
        if !settings.enabled {
            self.serverchan.clear();
            return;
        }
        self.serverchan
            .retain(|key, _| settings.send_keys.contains(key));
        for key in &settings.send_keys {
            if self.serverchan.contains_key(key) {
                continue;
            }
            let send_key = key.clone();
            if let Ok(worker) = Worker::start("serverchan", "ready", |queue, state| {
                serverchan::run(send_key, queue, state)
            }) {
                self.serverchan.insert(key.clone(), worker);
            }
        }
    }

    fn start_wecom(&mut self) {
        self.wecom = None;
        self.wecom_generation = crate::random_id();
        if self.settings.wecom.enabled {
            let settings = self.settings.wecom.clone();
            let generation = self.wecom_generation.clone();
            let actor = self.actor.clone();
            self.wecom = Worker::start("wecom", "connecting", |queue, state| {
                wecom::run(settings, generation, actor, queue, state)
            })
            .ok();
        }
    }

    pub(crate) fn request_for(&self, command: &Command, now: i64) -> Option<protocol::Request> {
        (self.settings.wecom.enabled
            && self.wecom_generation == command.generation
            && self
                .settings
                .wecom
                .authorizes(&command.user, &command.action))
        .then(|| command.request(&self.settings.wecom.bot_id, now))
    }

    pub(crate) fn publish(&self, event: &Event) {
        if self.serverchan.is_empty() && self.wecom.is_none() {
            return;
        }
        let Some(alert) = Alert::from_event(event) else {
            return;
        };
        for worker in self.serverchan.values() {
            worker.notify(alert.clone());
        }
        if let Some(worker) = &self.wecom
            && self
                .settings
                .wecom
                .recipients(alert.profile.as_deref())
                .is_some_and(|users| !users.is_empty())
        {
            worker.notify(alert);
        }
    }
}

fn write_settings(path: &Path, settings: &Settings) -> crate::Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().expect("settings parent"))?;
    // New credentials are written only after the destination file has private permissions.
    #[cfg(windows)]
    crate::security::protect(temp.path())?;
    if path.try_exists()? {
        planner_runtime::cache::reject_reparse(path)?;
    }
    serde_json::to_writer_pretty(&mut temp, settings)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[derive(Clone)]
struct Alert {
    profile: Option<String>,
    title: String,
    description: String,
    created: Instant,
}

impl Alert {
    fn from_event(event: &Event) -> Option<Self> {
        if event.kind != "alert" || event.data["active"] == false {
            return None;
        }
        let (title, description) = describe_alert(&event.data);
        Some(Self {
            profile: event.data["profile"].as_str().map(str::to_owned),
            title,
            description,
            created: Instant::now(),
        })
    }

    fn expired(&self) -> bool {
        self.created.elapsed() >= ALERT_LIFETIME
    }
}

fn sanitize_alert_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .take(max_chars)
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            '[' => '［',
            ']' => '］',
            '<' => '＜',
            '>' => '＞',
            _ => c,
        })
        .filter(|c| !c.is_control())
        .collect()
}

fn humanize_reason(reason: &str) -> String {
    let clean = sanitize_alert_text(reason, 220);
    let summary = if clean.contains("craft receipt unverified") {
        Some("加工站合成回执未确认，已触发安全中止")
    } else if clean.contains("emulator_not_running") {
        Some("模拟器未运行或连接已断开")
    } else if clean.contains("worker_failed") {
        Some("执行器进程异常退出")
    } else if clean.contains("recovery_required") {
        Some("执行结果未完整确认，需要核查恢复")
    } else if clean.contains("all credentials rejected") {
        Some("森空岛认证凭据已失效，请重新登录认证")
    } else {
        None
    };
    match summary {
        Some(zh) if clean != zh => format!("{zh}（{clean}）"),
        Some(zh) => zh.into(),
        None => clean,
    }
}

fn describe_alert(data: &Value) -> (String, String) {
    let kind = data["kind"].as_str().unwrap_or("alert");
    let missing_copilot = kind == "daily_preparation_issue"
        && matches!(
            data["diagnostic"]["kind"].as_str(),
            Some("copilot:missing" | "copilot:raid_missing")
        );
    let label = match kind {
        "configuration_invalid" => "配置无效",
        "startup_stalled" => "执行器启动超时",
        "mumu_identity_unavailable" => "无法识别 MuMu 实例",
        "recovery_required" => "操作需要恢复",
        "executor_exit_stalled" | "executor_cleanup_pending" => "执行器退出待确认",
        "terminal_publication_pending" => "执行结果待发布",
        "game_resources_pending" => "游戏资源待更新",
        "automatic_maintenance_admission_failed" => "自动维护提交失败",
        "automatic_maintenance_failed" => "自动维护失败",
        "daily_preparation_issue" if missing_copilot => "活动缺少作业",
        "daily_preparation_issue" => "日程准备遇到问题",
        "daily_failed" => "日程执行失败",
        "temporary_execution_failed" => "临时执行失败",
        "skland_checkin_failed" => "森空岛签到失败",
        "arkgacha_upload_failed" => "寻访记录上传失败（ArkGacha / EndGacha）",
        _ => "后台告警",
    };
    let profile = data["profile"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_alert_text(s, 48));
    let title = match &profile {
        Some(account) => format!("MAA Full Auto · [{account}] {label}"),
        None => format!("MAA Full Auto · {label}"),
    };

    let mut lines = Vec::new();
    if let Some(account) = &profile {
        lines.push(format!("- **账号**：{account}"));
    }
    if let Some(emulator) = data["emulator"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!(
            "- **模拟器**：{}",
            sanitize_alert_text(emulator, 64)
        ));
    }
    if let Some(maintenance) = data["maintenance"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!(
            "- **维护项**：{}",
            sanitize_alert_text(maintenance, 64)
        ));
    }
    lines.push(format!("- **告警类型**：{label}"));

    let reason_val = if missing_copilot {
        &data["diagnostic"]["reason"]
    } else {
        &data["reason"]
    };
    if let Some(reason) = reason_val.as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("- **原因**：{}", humanize_reason(reason)));
    }

    let short_ref = data["attempt_id"]
        .as_str()
        .or_else(|| data["operation_id"].as_str())
        .or_else(|| data["occurrence_id"].as_str())
        .map(|id| id.strip_prefix("temporary-").unwrap_or(id))
        .filter(|id| !id.is_empty())
        .map(|id| id.chars().take(8).collect::<String>());
    if let Some(code) = short_ref {
        lines.push(format!("- **追踪码**：`{code}`"));
    }

    (title, lines.join("\n"))
}

#[derive(Clone)]
struct State(Arc<Mutex<Status>>);

#[derive(Clone, Serialize)]
struct Status {
    connection: &'static str,
    last_delivery: Option<&'static str>,
    dropped: u64,
}

impl State {
    fn new(connection: &'static str) -> Self {
        Self(Arc::new(Mutex::new(Status {
            connection,
            last_delivery: None,
            dropped: 0,
        })))
    }
    fn connection(&self) -> &'static str {
        self.0.lock().unwrap().connection
    }
    fn set_connection(&self, connection: &'static str) {
        self.0.lock().unwrap().connection = connection;
    }
    fn delivery(&self, status: &'static str) {
        self.0.lock().unwrap().last_delivery = Some(status);
    }
    fn dropped(&self) {
        let mut status = self.0.lock().unwrap();
        status.dropped = status.dropped.saturating_add(1);
    }
}

fn public_status(enabled: bool, worker: Option<&Worker>) -> Status {
    worker.map_or_else(
        || Status {
            connection: if enabled { "unavailable" } else { "disabled" },
            last_delivery: None,
            dropped: 0,
        },
        |worker| worker.state.0.lock().unwrap().clone(),
    )
}

struct Worker {
    queue: mpsc::Sender<Alert>,
    state: State,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    fn start<F, Fut>(name: &str, initial: &'static str, run: F) -> std::io::Result<Self>
    where
        F: FnOnce(mpsc::Receiver<Alert>, State) -> Fut + Send + 'static,
        Fut: Future<Output = ()>,
    {
        let io = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let (queue, rx) = mpsc::channel(32);
        let (stop, stopped) = oneshot::channel();
        let state = State::new(initial);
        let send_state = state.clone();
        let thread = std::thread::Builder::new()
            .name(format!("integration-{name}"))
            .spawn(move || {
                io.block_on(async {
                    tokio::select! {
                        biased;
                        _ = stopped => {},
                        _ = run(rx, send_state) => {},
                    }
                });
                io.shutdown_background();
            })?;
        Ok(Self {
            queue,
            state,
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    fn notify(&self, alert: Alert) {
        if !matches!(self.state.connection(), "ready" | "connected")
            || self.queue.try_send(alert).is_err()
        {
            self.state.dropped();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{actor, runtime::NativeRuntime};

    #[test]
    fn rpc_persists_write_only_credentials_and_rejects_stale_edits() {
        let directory = tempfile::tempdir().unwrap();
        let options = crate::Options {
            config: directory.path().join("config.toml"),
            state_dir: directory.path().join("state"),
            web_port: None,
            web_address: None,
        };
        let old_key = "SCToriginalPrivate1111";
        let new_key = "sctp123tSecondPrivate2222";
        fs::create_dir_all(&options.state_dir).unwrap();
        fs::write(
            options.state_dir.join(SETTINGS_FILE),
            json!({"revision":"legacy","serverchan":{"enabled":false,"send_key":old_key},
                "wecom": wecom::Settings::default()})
            .to_string(),
        )
        .unwrap();
        let runtime = Arc::new(NativeRuntime {
            public: Default::default(),
            executable: std::env::current_exe().unwrap(),
        });
        let launch = || {
            actor::start_with_maintenance(
                options.clone(),
                crate::Endpoint {
                    version: 1,
                    address: "127.0.0.1:1".parse().unwrap(),
                    token: crate::random_id(),
                    generation: crate::random_id(),
                    started_at: String::new(),
                    pid: std::process::id(),
                },
                runtime.clone(),
                None,
            )
            .unwrap()
        };
        let call = |daemon: &actor::Handle, method: &str, params: Value| {
            daemon.call(protocol::Request {
                request_id: crate::random_id(),
                method: method.into(),
                params,
            })
        };
        let daemon = launch();
        let first = call(&daemon.handle, "integrations.get", json!({})).unwrap();
        let expected = &first["revision"];
        assert_eq!(first["serverchan"]["targets"][0]["mask"], "SCTori****1111");
        assert_eq!(
            first["serverchan"]["targets"][0]["status"]["connection"],
            "disabled"
        );
        assert_eq!(first["wecom"]["status"]["connection"], "disabled");

        let unsaved = call(
            &daemon.handle,
            "integrations.save",
            json!({
                "expected_revision": expected,
                "serverchan": {"enabled":true,"add_send_keys":["unaccepted-key"]}
            }),
        )
        .unwrap_err();
        assert_eq!(unsaved.code, Code::InvalidRequest);
        assert!(!unsaved.message.contains("unaccepted-key"));
        assert_eq!(
            call(&daemon.handle, "integrations.get", json!({})).unwrap(),
            first
        );

        let save = call(
            &daemon.handle,
            "integrations.save",
            json!({
                "expected_revision": expected,
                "serverchan": {"enabled":false,"add_send_keys":[new_key, old_key, new_key]},
                "wecom": {"enabled":false,"bot_id":"test-bot","secret":"wecom-test-cred",
                    "admins":["test-admin"],"routes":{"fixture":["test-user"]}},
            }),
        )
        .unwrap();
        assert_ne!(save["revision"], first["revision"]);
        assert_eq!(save["serverchan"]["targets"].as_array().unwrap().len(), 2);
        assert_eq!(save["serverchan"]["targets"][1]["mask"], "sctp12****2222");
        assert_eq!(save["wecom"]["secret_set"], true);
        for result in [
            save.clone(),
            call(&daemon.handle, "config.get", json!({})).unwrap(),
        ] {
            let json = result.to_string();
            assert!(!json.contains(old_key));
            assert!(!json.contains(new_key));
            assert!(!json.contains("wecom-test-cred"));
        }
        assert_eq!(
            call(
                &daemon.handle,
                "integrations.save",
                json!({
                    "expected_revision": expected,
                    "serverchan":{"enabled":false,"remove_send_keys":[0]}
                })
            )
            .unwrap_err()
            .code,
            Code::Conflict
        );
        let _ = daemon.handle.sender.send(Message::Drain(false, false));
        assert_eq!(daemon.join.join().unwrap(), 0);

        let restarted = launch();
        let loaded = call(&restarted.handle, "integrations.get", json!({})).unwrap();
        assert_eq!(save, loaded);
        let retained = call(
            &restarted.handle,
            "integrations.save",
            json!({
                "expected_revision": loaded["revision"],
                "serverchan":{"enabled":false,"remove_send_keys":[1]}
            }),
        )
        .unwrap();
        assert_eq!(
            retained["serverchan"]["targets"],
            first["serverchan"]["targets"]
        );
        let cleared = call(
            &restarted.handle,
            "integrations.save",
            json!({
                "expected_revision": retained["revision"],
                "serverchan":{"enabled":false,"remove_send_keys":[0]},
                "wecom":{"enabled":false,"bot_id":"test-bot","secret":"","admins":[],"routes":{}}
            }),
        )
        .unwrap();
        assert_eq!(cleared["wecom"]["secret_set"], false);
        assert_eq!(cleared["serverchan"]["targets"], json!([]));
        let saved_source = fs::read_to_string(options.state_dir.join(SETTINGS_FILE)).unwrap();
        assert!(!saved_source.contains(old_key));
        assert!(!saved_source.contains(new_key));
        assert!(!saved_source.contains("wecom-test-cred"));
        let _ = restarted.handle.sender.send(Message::Drain(false, false));
        assert_eq!(restarted.join.join().unwrap(), 0);
    }

    #[test]
    fn sends_each_alert_to_all_keys_and_keeps_retained_worker_state_on_removal() {
        let directory = tempfile::tempdir().unwrap();
        let (actor, _) = std::sync::mpsc::sync_channel(1);
        let mut clients = Clients::open(directory.path(), actor);
        let (accepted, rejected) = ("SCTacceptedPrivate1111", "sctp123tRejectedPrivate2222");
        clients.settings.serverchan.enabled = true;
        clients.settings.serverchan.send_keys = vec![accepted.into(), rejected.into()];
        let (sent, delivered) = std::sync::mpsc::channel();
        for (key, status) in [(accepted, "accepted"), (rejected, "rejected")] {
            let sent = sent.clone();
            let worker = Worker::start(
                "serverchan-test",
                "ready",
                move |mut queue, state| async move {
                    let alert = queue.recv().await.unwrap();
                    state.delivery(status);
                    sent.send((alert.title, status)).unwrap();
                },
            )
            .unwrap();
            clients.serverchan.insert(key.into(), worker);
        }
        clients.publish(&Event {
            sequence: 0,
            kind: "alert".into(),
            data: json!({"kind":"daily_failed"}),
        });
        let mut outcomes = Vec::new();
        for _ in 0..2 {
            let (title, status) = delivered.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(title, "MAA Full Auto · 日程执行失败");
            outcomes.push(status);
        }
        outcomes.sort_unstable();
        assert_eq!(outcomes, ["accepted", "rejected"]);
        assert_eq!(
            clients.summary()["serverchan"]["targets"][1]["status"]["last_delivery"],
            "rejected"
        );
        let saved = clients
            .save(json!({
                "expected_revision": clients.settings.revision,
                "serverchan": {"enabled":true,"remove_send_keys":[1]}
            }))
            .unwrap();
        let targets = saved["serverchan"]["targets"].as_array().unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0]["status"]["last_delivery"], "accepted");
    }

    #[test]
    fn notice_projects_active_alerts_without_arbitrary_payloads() {
        let mut event = Event {
            sequence: 0,
            kind: "alert".into(),
            data: json!({"kind":"temporary_execution_failed", "profile":"fixture",
                "reason":"worker_failed", "debug":{"access_token":"private"}}),
        };
        let alert = Alert::from_event(&event).unwrap();
        assert_eq!(alert.profile.as_deref(), Some("fixture"));
        assert_eq!(alert.title, "MAA Full Auto · [fixture] 临时执行失败");
        assert!(alert.description.contains("执行器进程异常退出"));
        assert!(alert.description.contains("worker_failed"));
        assert!(!alert.description.contains("private"));
        event.data["active"] = json!(false);
        assert!(Alert::from_event(&event).is_none());
    }
}
