//! Credential-free lifecycle/progress reporting. Raw error text, URLs, command
//! lines, authentication payloads and Core callback JSON are deliberately excluded.
use planner_core::state::logs::{LogCursor, LogRecord};
#[cfg(all(test, windows))]
use planner_runtime::cancellation::Cancellation;
use planner_runtime::snapshots::Http;
use planner_runtime::worker::TaskKind;
use std::{io::Write, time::Instant};
pub type Sink<'a> = dyn Fn(LogRecord) + Send + Sync + 'a;
pub fn record(channel: &str, level: &str, stage: &str, message: &str) -> LogRecord {
    LogRecord {
        timestamp: chrono::Utc::now().to_rfc3339(),
        level: level.into(),
        channel: channel.into(),
        message: message.into(),
        stage: Some(stage.into()),
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActiveRun {
    profile: String,
    emulator: String,
    scheme: String,
    schedule: Option<String>,
    round: Option<&'static str>,
    retry_number: u32,
    started_at: i64,
    current_task: Option<&'static str>,
    pub finishing: bool,
}

impl ActiveRun {
    pub fn start(
        store: &planner_core::state::Store,
        binding: &crate::runtime::Binding,
        daily: Option<&crate::daily::Occurrence>,
        now: i64,
    ) -> Self {
        let run = Self {
            profile: binding.profile.clone(),
            emulator: binding.emulator_name.clone(),
            scheme: daily
                .map_or("手动 Core 任务", |row| {
                    row.definition.scheme_name().unwrap_or("临时日程")
                })
                .into(),
            schedule: daily.and_then(|row| {
                row.definition
                    .schedule
                    .timetable
                    .as_ref()
                    .map(|entry| entry.id.clone())
            }),
            round: daily.map(|row| row.round.name()),
            retry_number: daily.map_or(0, |row| row.retry_number),
            started_at: now,
            current_task: None,
            finishing: false,
        };
        let mut context = vec![format!("开始执行「{}」", run.scheme)];
        if let Some(schedule) = &run.schedule
            && schedule != &run.scheme
        {
            context.push(format!("日程「{schedule}」"));
        }
        context.push(format!("MuMu「{}」", run.emulator));
        match run.round {
            Some("infrast") => context.push("基建轮".into()),
            Some("remaining") => context.push("其它任务轮".into()),
            _ => (),
        }
        if run.retry_number > 0 {
            context.push(format!("第 {} 次重试", run.retry_number));
        } else if daily.is_some_and(|row| row.source == crate::daily::Source::ManualRetry) {
            context.push("手动补跑".into());
        }
        run.log(store, "run", &format!("{}。", context.join(" · ")), now);
        run
    }

    pub fn task_changed(
        &mut self,
        store: &planner_core::state::Store,
        task: Option<TaskKind>,
        now: i64,
    ) {
        let label = task.map(task_label);
        if self.current_task != label {
            self.current_task = label;
            if let Some(label) = label {
                let message = match task {
                    Some(TaskKind::Startup | TaskKind::Closedown) => format!("正在{label}。"),
                    _ => format!("正在执行{label}。"),
                };
                self.log(store, "task", &message, now);
            }
        }
    }

    fn log(&self, store: &planner_core::state::Store, stage: &str, message: &str, now: i64) {
        let mut entry = record(&format!("profile:{}", self.profile), "info", stage, message);
        if let Some(timestamp) = chrono::DateTime::from_timestamp(now, 0) {
            entry.timestamp = timestamp.to_rfc3339();
        }
        let _ = store.append_log(&entry);
    }
}

fn task_label(task: TaskKind) -> &'static str {
    match task {
        TaskKind::Startup => "启动游戏与登录",
        TaskKind::Closedown => "关闭游戏",
        TaskKind::Infrast => "基建换班",
        TaskKind::Processing => "加工站制造",
        TaskKind::Recruit => "公开招募",
        TaskKind::Credit => "信用与采购",
        TaskKind::Rewards => "日常领奖",
        TaskKind::Fight => "作战",
        TaskKind::Annihilation => "剿灭作战",
        TaskKind::Copilot => "作业战斗",
        TaskKind::ActivityClearance => "活动推关",
        TaskKind::ActivityReward => "活动领奖",
        TaskKind::ActivityShop => "活动商店兑换",
        TaskKind::Sss => "保全派驻",
        TaskKind::Stronghold => "卫戍协议",
        TaskKind::Other => "自定义 Core 任务",
    }
}

pub(crate) fn daily_round(
    store: &planner_core::state::Store,
    row: &crate::daily::Occurrence,
    report: &crate::daily::BusinessReport,
    phase: crate::daily::Phase,
) {
    use crate::daily::{BusinessState, Phase};
    use planner_execution::ExecutionStatus;
    use planner_planning::daily::{BusinessKind, LifecyclePhase};
    let (level, title) = match phase {
        Phase::Succeeded => ("info", "本轮完成"),
        Phase::Skipped => ("info", "本轮已跳过"),
        Phase::RetryWaiting => ("warning", "本轮存在未完成的任务"),
        Phase::Pending => ("info", "本轮暂停，优先补班"),
        Phase::Cancelled => ("warning", "本轮已取消"),
        Phase::RecoveryRequired => ("error", "本轮结果待恢复确认"),
        _ => ("error", "本轮失败"),
    };
    let mut details = Vec::new();
    let mut completed = Vec::new();
    let mut important_skip = false;
    for task in &report.tasks {
        let kind = row
            .business_manifest
            .iter()
            .find(|entry| entry.id == task.id)
            .map(|entry| &entry.kind);
        let label = match kind {
            Some(BusinessKind::Configured {
                task_index,
                task_type,
            }) => {
                if row
                    .definition
                    .schedule
                    .tasks
                    .get(*task_index)
                    .is_some_and(|task| task.annihilation())
                {
                    "剿灭"
                } else {
                    task_label(TaskKind::from_core(task_type))
                }
            }
            Some(BusinessKind::Reward { .. }) => "活动领奖",
            Some(BusinessKind::Lifecycle {
                phase: LifecyclePhase::Startup,
            }) => "启动与登录",
            Some(BusinessKind::Lifecycle {
                phase: LifecyclePhase::CloseDown,
            }) => "关闭游戏",
            None => "任务",
        };
        let reason = task.reason.as_deref().unwrap_or_default();
        match task.status {
            BusinessState::Completed if !matches!(kind, Some(BusinessKind::Lifecycle { .. })) => {
                if !completed.contains(&label) {
                    completed.push(label);
                }
            }
            BusinessState::Skipped if reason == "weekly_annihilation_not_needed" => {
                details.push("本轮无需剿灭".into());
            }
            BusinessState::Skipped if reason == "annihilation_deferred_for_activity" => {
                details.push("活动处于补救时间，剿灭推迟到活动关关闭后".into());
            }
            BusinessState::Skipped if reason == "sss_already_complete" => {
                details.push("本期保全已完成".into());
            }
            BusinessState::Skipped if reason == "sss_proxy_shortage_cooldown" => {
                details.push("今日保全代理卡不足，已跳过".into());
            }
            BusinessState::Skipped if reason == "sss_unavailable" => {
                details.push("保全数据暂不可用，已跳过".into());
            }
            BusinessState::Skipped if reason == "claim_button_absent" => {
                details.push("活动无奖励可领".into());
            }
            BusinessState::Skipped
                if report.outcome.as_ref().is_some_and(|outcome| {
                    outcome
                        .businesses
                        .iter()
                        .any(|entry| entry.id == task.id && entry.infrast_plan_rejected())
                }) =>
            {
                important_skip = true;
                details.push("Core 拒绝排班方案，已跳过基建和加工".into());
            }
            BusinessState::Skipped if label == task_label(TaskKind::ActivityClearance) => {
                let reason = match reason {
                    "reopen_insufficient_sanity" => "理智不足",
                    "activity_closed" => "活动已关闭",
                    reason => reason,
                };
                details.push(format!("{label}已跳过，{reason}"));
            }
            BusinessState::Skipped if !matches!(kind, Some(BusinessKind::Lifecycle { .. })) => {
                let reason = match reason {
                    "reopen_insufficient_sanity" => "，理智不足",
                    _ => "",
                };
                details.push(format!("{label}已跳过{reason}"));
            }
            BusinessState::Failed | BusinessState::Unknown => {
                let status = if task.status == BusinessState::Failed {
                    "失败"
                } else {
                    "结果未确认"
                };
                let reason = match reason {
                    "explicit_battle_defeat"
                    | "reopen_battle_defeat"
                    | "three_consecutive_defeats" => "，战斗失败",
                    "no_tutorial_copilot" | "reopen_script_unavailable" => "，缺少可用作业",
                    "infrast_roster_mismatch" => "，名单复核不符",
                    _ => "",
                };
                details.push(format!("{label}{status}{reason}"));
            }
            _ => {}
        }
    }
    for shop in report
        .outcome
        .iter()
        .flat_map(|outcome| &outcome.businesses)
        .flat_map(|business| {
            business
                .details
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(key, _)| key.starts_with("shop:"))
                .map(|(_, report)| &report["business"])
        })
    {
        let message = match (shop["status"].as_str(), shop["reason"].as_str()) {
            (Some("succeeded"), _) => "活动商店兑换完成",
            (Some("skipped"), Some("insufficient_currency")) => "活动商店货币不足",
            (Some("skipped"), Some("StagesIncomplete" | "RegionsNotOpen")) => {
                "活动商店等待关卡完成"
            }
            (Some("failed" | "unknown"), _) => "活动商店结果待确认",
            _ => continue,
        };
        if !details.iter().any(|detail| detail == message) {
            details.push(message.into());
        }
    }
    if !completed.is_empty() {
        details.push(format!("已完成{}", completed.join("、")));
    }
    if let Some(reason) = report
        .outcome
        .as_ref()
        .and_then(|outcome| match outcome.status {
            ExecutionStatus::Disconnected => Some("Core 已断开连接"),
            ExecutionStatus::TimedOut => Some("执行超时"),
            _ => None,
        })
    {
        details.push(reason.into());
    }
    if phase == Phase::RetryWaiting {
        let next = if row.queue.is_some() {
            "轮到队首时执行".to_owned()
        } else {
            chrono::DateTime::from_timestamp(row.due_at, 0)
                .map(|at| {
                    format!(
                        "最早 {} 执行",
                        at.with_timezone(&chrono_tz::Asia::Shanghai)
                            .format("%H:%M:%S")
                    )
                })
                .unwrap_or_else(|| "等待到期".into())
        };
        details.insert(0, format!("已安排第 {} 次重试，{next}", row.retry_number));
    } else if row.phase == Phase::AwaitingAudit {
        details.push("等待森空岛基建复核".into());
    }
    details.dedup();
    let severity = if important_skip && level == "info" {
        "warning"
    } else {
        level
    };
    let message = std::iter::once(title)
        .chain(details.iter().take(12).map(String::as_str))
        .collect::<Vec<_>>()
        .join(" · ");
    let _ = store.append_log(&record(
        &format!("profile:{}", row.profile),
        severity,
        "execution",
        &message,
    ));
}
pub fn safe_failure(error: &(dyn std::error::Error + 'static)) -> &'static str {
    match error.downcast_ref::<crate::account::Error>() {
        Some(crate::account::Error::LoginPhoneRequired) => {
            return "共用模拟器需要森空岛手机号，请在 WebUI 为该账号重新认证。";
        }
        Some(crate::account::Error::AmbiguousLogin) => {
            return "共用模拟器上的两个账号具有相同的官服脱敏号码，无法区分。";
        }
        _ => {}
    }
    use planner_runtime::Error;
    match error.downcast_ref::<Error>() {
        Some(Error::NotRunning(_)) => "模拟器未运行；自动日程不会启动已关闭的模拟器。",
        Some(Error::MuMuIdentityUnavailable { .. }) => {
            "无法读取 MuMu 实例的 Windows 进程归属，请检查后台与模拟器的权限和登录会话。"
        }
        Some(Error::Cancelled) => "准备已取消。",
        Some(Error::HttpStatus { .. }) => "公共资源服务器返回错误状态，请检查网络或稍后重试。",
        Some(Error::Io(_)) => "文件或系统操作失败，请检查路径、目录权限和磁盘空间。",
        Some(Error::Invalid(message) | Error::Runtime(message)) => match message.as_str() {
            "MuMu device does not uniquely belong to this Windows session"
            | "cannot observe MuMu process owner; refusing session admission" => {
                "无法验证 MuMu 实例的所属会话，请检查 MuMu 与后台的 Windows 用户、会话和管理员权限是否一致。"
            }
            "MuMu engine belongs to another Windows session" => {
                "MuMu 引擎位于另一 Windows 会话，当前后台不能复用。"
            }
            "MuMu installation not found; configure mumu.path" => {
                "未找到 MuMu 安装，请在全局设置中填写安装目录。"
            }
            "multiple MuMu installations found; configure mumu.path" => {
                "检测到多个 MuMu 安装，请在全局设置中明确指定目录。"
            }
            "MuMu installation executables are missing" => "MuMu 安装目录缺少所需组件。",
            _ => "准备组件检查未通过，请核对模拟器、资源及组件版本。",
        },
        Some(Error::Json(_)) => "资源或组件返回的数据格式无效。",
        None if error.downcast_ref::<std::io::Error>().is_some() => {
            "文件或系统操作失败，请检查路径、目录权限和磁盘空间。"
        }
        _ => "准备失败，请检查网络、模拟器及资源配置。",
    }
}
/// Wrap only public snapshot downloads. Progress is real written bytes and is
/// throttled; no account HTTP request or URL is passed to the log sink.
pub struct ProgressHttp<'a> {
    pub inner: &'a dyn Http,
    pub sink: &'a Sink<'a>,
    pub quiet_small: bool,
}
fn source(url: &str) -> (&'static str, &'static str) {
    if url.contains("MaaResource") {
        if url.ends_with("version.json") {
            ("resources", "MAA 公共资源版本信息")
        } else {
            ("resources", "MAA 公共资源包")
        }
    } else if url.contains("api.maa.plus") {
        ("hot_update", "MAA 热更新资源")
    } else if url.ends_with(".zip") {
        ("core", "MAA Core 安装包")
    } else {
        ("core", "MAA Core 版本信息")
    }
}
impl Http for ProgressHttp<'_> {
    fn core_archive(
        &self,
        url: &str,
        size: u64,
        destination: &std::path::Path,
    ) -> planner_runtime::Result<bool> {
        (self.sink)(record(
            "daemon",
            "info",
            "core",
            "正在准备 MAA Core 的运行库和资源。",
        ));
        self.inner.core_archive(url, size, destination)
    }
    fn download(
        &self,
        url: &str,
        output: &mut dyn Write,
        max_bytes: u64,
    ) -> planner_runtime::Result<u64> {
        let (stage, label) = source(url);
        let emit =
            |level: &str, message: &str| (self.sink)(record("daemon", level, stage, message));
        if !self.quiet_small {
            emit("info", &format!("正在下载{label}。"));
        }
        let started = Instant::now();
        struct ProgressWriter<'a> {
            output: &'a mut dyn Write,
            bytes: u64,
            reported: u64,
            last: Instant,
            notify: &'a dyn Fn(u64),
        }
        impl Write for ProgressWriter<'_> {
            fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
                let n = self.output.write(buffer)?;
                self.bytes += n as u64;
                if (self.bytes - self.reported >= 8 * 1024 * 1024
                    && self.last.elapsed().as_secs() >= 1)
                    || self.last.elapsed().as_secs() >= 5
                {
                    (self.notify)(self.bytes);
                    self.reported = self.bytes;
                    self.last = Instant::now();
                }
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.output.flush()
            }
        }
        let notify = |bytes: u64| {
            emit(
                "info",
                &format!(
                    "{label}已下载 {:.1} MiB。",
                    bytes as f64 / (1024.0 * 1024.0)
                ),
            )
        };
        let mut writer = ProgressWriter {
            output,
            bytes: 0,
            reported: 0,
            last: Instant::now(),
            notify: &notify,
        };
        match self.inner.download(url, &mut writer, max_bytes) {
            Ok(bytes) => {
                if !self.quiet_small || bytes >= 8 * 1024 * 1024 || started.elapsed().as_secs() >= 5
                {
                    emit("info", &format!("{label}下载完成：{bytes} 字节。"));
                }
                Ok(bytes)
            }
            Err(error) => {
                emit(
                    "error",
                    &format!("{label}下载失败。{}", safe_failure(&error)),
                );
                Err(error)
            }
        }
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub after: Option<u64>,
    pub before: Option<LogCursor>,
    #[serde(default)]
    order: LogOrder,
    #[serde(default = "limit")]
    pub limit: usize,
    pub channel: Option<String>,
}
#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum LogOrder {
    #[default]
    Oldest,
    Newest,
}
fn limit() -> usize {
    200
}
pub fn query(
    store: &planner_core::state::Store,
    params: serde_json::Value,
) -> crate::protocol::Reply {
    let p: Query = crate::protocol::parse(params)?;
    let channel = p.channel.as_deref();
    let page = match p.order {
        LogOrder::Oldest if p.before.is_none() => {
            store.logs(p.after.unwrap_or(0), p.limit, channel)?
        }
        LogOrder::Newest if p.after.is_none() => store.newest_logs(p.before, p.limit, channel)?,
        _ => {
            return Err(crate::protocol::ApiError::new(
                crate::protocol::Code::InvalidRequest,
                "use before with newest or after with oldest",
            ));
        }
    };
    serde_json::to_value(page).map_err(|_| {
        crate::protocol::ApiError::new(
            crate::protocol::Code::InternalError,
            "log serialization failed",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn newest_page_uses_timestamps_and_catches_new_arrivals_without_skipping_older_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = planner_core::state::Store::open(dir.path()).unwrap();
        for (timestamp, channel) in [
            ("2026-11-29T04:00:02Z", "daemon"),
            ("2026-11-29T04:00:03Z", "profile:fixture"),
            ("2026-11-29T04:00:02Z", "daemon"),
            ("2026-11-29T04:00:01Z", "profile:fixture"),
        ] {
            let mut entry = record(channel, "info", "test", "fixture");
            entry.timestamp = timestamp.into();
            store.append_log(&entry).unwrap();
        }
        let latest = query(&store, json!({"order":"newest","limit":2})).unwrap();
        assert_eq!(latest["entries"][0]["sequence"], 2);
        assert_eq!(latest["entries"][1]["sequence"], 3);
        assert_eq!(latest["nextAfter"], 4);
        assert_eq!(latest["hasMore"], true);

        let mut arrival = record("daemon", "info", "test", "new");
        arrival.timestamp = "2026-11-29T04:00:04Z".into();
        store.append_log(&arrival).unwrap();
        let older = query(
            &store,
            json!({"order":"newest","before":latest["nextBefore"],"limit":2}),
        )
        .unwrap();
        assert_eq!(older["entries"][0]["sequence"], 1);
        assert_eq!(older["entries"][1]["sequence"], 4);
        assert_eq!(older["hasMore"], false);
        let arrivals = query(&store, json!({"after":latest["nextAfter"],"limit":2})).unwrap();
        assert_eq!(arrivals["entries"].as_array().unwrap().len(), 1);
        assert_eq!(arrivals["entries"][0]["sequence"], 5);
    }
    struct Source {
        fail: bool,
    }
    impl Http for Source {
        fn download(
            &self,
            _url: &str,
            out: &mut dyn Write,
            _max: u64,
        ) -> planner_runtime::Result<u64> {
            if self.fail {
                return Err(planner_runtime::Error::Runtime(
                    "password=fake-secret token=fake-secret https://private/?secret=fake-secret"
                        .into(),
                ));
            }
            out.write_all(b"downloaded bytes")?;
            Ok(16)
        }
    }
    #[test]
    fn downloads_report_real_bytes_on_daemon_channel_without_urls_or_raw_errors() {
        for fail in [false, true] {
            let entries = Mutex::new(Vec::new());
            let sink = |entry| entries.lock().unwrap().push(entry);
            let source = Source { fail };
            let http = ProgressHttp {
                quiet_small: false,
                inner: &source,
                sink: &sink,
            };
            let mut output = Vec::new();
            assert_eq!(
                http.download("https://example.test/?token=fake-secret", &mut output, 100)
                    .is_err(),
                fail
            );
            if !fail {
                assert_eq!(output, b"downloaded bytes");
            }
            let records: Vec<LogRecord> = entries.into_inner().unwrap();
            assert_eq!(records.len(), 2);
            assert!(records.iter().all(|r| r.channel == "daemon"));
            assert_eq!(records[1].level, if fail { "error" } else { "info" });
            assert!(
                !serde_json::to_string(&records)
                    .unwrap()
                    .contains("fake-secret")
            );
        }
    }
    #[cfg(windows)]
    #[test]
    fn native_preparation_failure_is_reported_before_any_game_or_network_action() {
        use crate::runtime::Runtime;
        use serde_json::json;
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("planner-daemon.exe"), []).unwrap();
        let documents = planner_core::config::workspace::Documents {
            daemon: format!(
                "mumu={}\n{}",
                json!(temp.path().join("missing-mumu")),
                planner_core::config::workspace::DEFAULT_CONFIG
            ),
            accounts: [(
                "fixture".into(),
                "name='fixture'\nenabled=true\n[[schemes]]\nid='test'\ntasks=['fight']\n".into(),
            )]
            .into(),
        };
        let snapshot = planner_core::config::Snapshot::parse(
            &documents.encode().unwrap(),
            &temp.path().join("config.toml"),
        )
        .unwrap();
        let request = crate::production::preview_request(
            &snapshot,
            "fixture",
            &snapshot.config.schedules[0].id,
            chrono::Utc::now().timestamp(),
            &Default::default(),
            temp.path(),
        )
        .unwrap();
        let runtime = crate::runtime::NativeRuntime {
            public: Default::default(),
            executable: temp.path().join("planner-daemon.exe"),
        };
        let entries = Mutex::new(Vec::new());
        let sink = |entry| entries.lock().unwrap().push(entry);
        assert!(
            runtime
                .prepare_daily_logged(
                    &request,
                    &snapshot,
                    temp.path(),
                    &Cancellation::new(),
                    &sink
                )
                .is_err()
        );
        let entries: Vec<LogRecord> = entries.into_inner().unwrap();
        assert!(
            entries
                .iter()
                .any(|entry| entry.level == "error" && entry.stage.as_deref() == Some("emulator"))
        );
        assert!(
            entries
                .iter()
                .all(|entry| entry.channel == "profile:fixture")
        );
    }
    #[test]
    fn query_defaults_pages_and_rejects_invalid_channels_and_limits() {
        let root = tempfile::tempdir().unwrap();
        let store = planner_core::state::Store::open(root.path()).unwrap();
        for channel in ["daemon", "profile:fixture", "daemon"] {
            store
                .append_log(&record(channel, "info", "download", "公共资源下载中。"))
                .unwrap();
        }
        let default = query(&store, serde_json::json!({})).unwrap();
        assert_eq!(default["entries"].as_array().unwrap().len(), 3);
        assert_eq!(default["nextAfter"], 3);
        assert_eq!(default["hasMore"], false);
        let filtered = query(
            &store,
            serde_json::json!({"after":1,"limit":1,"channel":"profile:fixture"}),
        )
        .unwrap();
        assert_eq!(filtered["entries"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["entries"][0]["sequence"], 2);
        assert_eq!(filtered["nextAfter"], 2);
        assert_eq!(filtered["hasMore"], false);
        let empty = query(
            &store,
            serde_json::json!({"after":99,"channel":"profile:fixture"}),
        )
        .unwrap();
        assert_eq!(empty["entries"], serde_json::json!([]));
        assert_eq!(empty["nextAfter"], 99);
        assert_eq!(empty["hasMore"], false);
        for params in [
            serde_json::json!({"limit":0}),
            serde_json::json!({"limit":501}),
            serde_json::json!({"channel":"profile:"}),
            serde_json::json!({"channel":"other"}),
            serde_json::json!({"after":u64::MAX}),
        ] {
            assert_eq!(
                query(&store, params).unwrap_err().code,
                crate::protocol::Code::InvalidRequest
            );
        }
    }
    #[test]
    fn session_permission_failure_has_actionable_detail() {
        let error = planner_runtime::Error::Runtime(
            "MuMu device does not uniquely belong to this Windows session".into(),
        );
        assert!(safe_failure(&error).contains("管理员权限"));
    }
}
