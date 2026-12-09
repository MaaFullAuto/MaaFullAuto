//! Start the single writer, run its message loop and coordinate draining.
use super::automatic_maintenance;
use super::job::worker_log;
use super::{Actor, Handle, Message, Subscription};
use crate::protocol::{ApiError, Code};
use crate::runtime::Runtime;
use crate::{Endpoint, Options, Result, daily};
use planner_core::state::Store;
use planner_runtime::cancellation::Cancellation;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

pub struct Running {
    pub handle: Handle,
    pub join: std::thread::JoinHandle<i32>,
}
struct StopGuard(Arc<Cancellation>);
impl Drop for StopGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}
pub fn start(options: Options, endpoint: Endpoint, runtime: Arc<dyn Runtime>) -> Result<Running> {
    let backend = Arc::new(crate::maintenance::NativeBackend {
        executable: std::env::current_exe()?,
    });
    start_with_maintenance(options, endpoint, runtime, Some(backend))
}
pub fn start_with_maintenance(
    options: Options,
    endpoint: Endpoint,
    runtime: Arc<dyn Runtime>,
    maintenance_backend: Option<Arc<dyn crate::maintenance::Backend>>,
) -> Result<Running> {
    let (tx, rx) = mpsc::sync_channel(256);
    let stopped = Arc::new(Cancellation::new());
    let handle = Handle {
        sender: tx.clone(),
        stopped: stopped.clone(),
    };
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let join = std::thread::spawn(move || {
        let _stop_guard = StopGuard(stopped.clone());
        let result = (|| -> Result<i32> {
            fs::create_dir_all(options.state_dir.join(crate::retention::WORK_DIR))?;
            fs::create_dir_all(options.state_dir.join(crate::retention::DIAGNOSTICS_DIR))?;
            let mut store = Store::open_workspace(&options.state_dir)?;
            daily::recover(&mut store, runtime.now())?;
            let automatic_started_at = runtime.now();
            automatic_maintenance::migrate_exemption(&mut store, automatic_started_at)?;
            let integrations = crate::integrations::Clients::open(&options.state_dir, tx.clone());
            let mut actor = Actor {
                emulator_startup: None,
                boss_key: crate::boss_key::Toggle::default(),
                options,
                endpoint,
                store,
                snapshot: None,
                observed_revision: None,
                runtime,
                sender: tx,
                integrations,
                jobs: BTreeMap::new(),
                waiting_for_handoff: BTreeMap::new(),
                audits: BTreeMap::new(),
                checkin_inflight: std::collections::BTreeSet::new(),
                arkgacha_inflight: std::collections::BTreeSet::new(),
                subscribers: BTreeMap::new(),
                log_subscribers: BTreeMap::new(),
                last_log: 0,
                last_event: 0,
                active_alerts: BTreeMap::new(),
                draining: false,
                store_failed: false,
                restart: false,
                force: false,
                queries: 0,
                maintenance: false,
                maintenance_pending: false,
                automatic_started_at,
                activity_gc_at: None,
                maintenance_backend,
            };
            actor.restore()?;
            actor.restore_maintenance()?;
            let _ = actor.reload_config();
            let _ = actor.store.append_log(&crate::logging::record(
                "daemon",
                "info",
                "lifecycle",
                "守护进程已启动。",
            ));
            actor.sync_alerts()?;
            actor.drain_if_store_failed();
            actor.publish();
            if let Some(startup) = actor
                .snapshot
                .as_ref()
                .filter(|_| !actor.draining)
                .and_then(|s| actor.runtime.emulator_startup(s))
            {
                let cancel = Arc::new(Cancellation::new());
                actor.emulator_startup = Some(cancel.clone());
                let sender = actor.sender.clone();
                let state_dir = actor.options.state_dir.clone();
                std::thread::spawn(move || {
                    let result =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| startup(&cancel)));
                    let unsettled = matches!(&result, Ok(Err(error)) if matches!(
                        error.downcast_ref::<crate::service::Error>(), Some(crate::service::Error::Unsettled(_))
                    ));
                    let error = match result {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => Some(error.to_string()),
                        Err(_) => Some("MuMu startup thread panicked".into()),
                    };
                    if let Some(error) = error {
                        crate::daemon_log::report(
                            &state_dir,
                            format_args!("MuMu startup: {error}"),
                        );
                        let _ = sender.send(Message::Log(crate::logging::record(
                            "daemon",
                            "warning",
                            "emulator_startup",
                            if unsettled {
                                "MuMu 启动结果未确认，自动启动已暂停。请检查 mumu-startup-pending.jsonl 和 daemon.log。"
                            } else {
                                "启动 MuMu 失败，请检查模拟器绑定及 daemon.log。"
                            },)));
                    }
                    let _ = sender.send(Message::EmulatorStartupDone);
                });
            }
            let _ = ready_tx.send(true);
            Ok(actor.run(rx))
        })();
        stopped.cancel();
        if result.is_err() {
            let _ = ready_tx.send(false);
        }
        result.unwrap_or(1)
    });
    if !ready_rx.recv_timeout(Duration::from_secs(180))? {
        return Err("daemon state initialization failed".into());
    }
    Ok(Running { handle, join })
}

impl Actor {
    fn run(&mut self, receiver: Receiver<Message>) -> i32 {
        let mut timeout = Some(Duration::ZERO);
        loop {
            let received = match timeout {
                Some(wait) => receiver.recv_timeout(wait),
                None => receiver
                    .recv()
                    .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
            };
            match received {
                Ok(Message::Wake) => {}
                Ok(Message::RecoveryDone(id, exited)) => self.recovery_done(&id, exited),
                Ok(Message::EmulatorStartupDone) => self.emulator_startup = None,
                Ok(Message::BossKey) if !self.draining && self.emulator_startup.is_none() => {
                    let snapshot = self.snapshot.as_ref();
                    if let Some((snapshot, visible)) = self.boss_key.begin(snapshot) {
                        self.queries += 1;
                        let sender = self.sender.clone();
                        std::thread::spawn(move || {
                            let success =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    crate::boss_key::set_visible(&snapshot, visible)
                                }))
                                .is_ok_and(|result| result.is_ok());
                            let _ = sender.send(Message::BossKeyDone(visible, success));
                        });
                    }
                }
                Ok(Message::BossKey) => {}
                Ok(Message::BossKeyDone(visible, success)) => {
                    self.queries = self.queries.saturating_sub(1);
                    self.boss_key.finish(visible, success);
                    let message = match (visible, success) {
                        (false, true) => "已向所有已配置的运行中 MuMu 发送隐藏命令。",
                        (true, true) => "已向所有已配置的运行中 MuMu 发送显示命令。",
                        (false, false) => {
                            "部分 MuMu 隐藏命令失败；下次按 Alt+Q 将尝试恢复。请检查实例名称、权限和会话。"
                        }
                        (true, false) => {
                            "部分 MuMu 显示命令失败；下次按 Alt+Q 将重试恢复。请检查实例名称、权限和会话。"
                        }
                    };
                    let _ = self.store.append_log(&crate::logging::record(
                        "daemon",
                        if success { "info" } else { "warning" },
                        "boss_key",
                        message,
                    ));
                }
                Ok(Message::Rpc(request, reply)) => {
                    if let Some(result) = self.rpc(&request, reply.clone()) {
                        let _ = reply.send(result);
                    }
                }
                Ok(Message::WeComCommand(command, reply)) => {
                    if !reply.is_closed() {
                        let request = self.integrations.request_for(&command, self.runtime.now());
                        let result = request.and_then(|mut request| {
                            // The same message can be replayed by WeCom after reconnecting.
                            if request.method == "daily.run"
                                && let Some(key) = request.params["idempotency_key"].as_str()
                                && let Ok(Some(previous)) = self.store.find(key)
                                && previous.request.action == request.method
                            {
                                request.params["expires_at"] =
                                    previous.request.params["expires_at"].clone();
                            }
                            let (sender, _) = mpsc::sync_channel(1);
                            self.rpc(&request, sender)
                        });
                        let _ = reply.send(result);
                    }
                }
                Ok(Message::Prepared(id, result)) => self.prepared(&id, *result),
                Ok(Message::Log(record)) => {
                    let _ = self.store.append_log(&record);
                }
                Ok(Message::DailyPrepared(id, result)) => self.daily_prepared(&id, *result),
                Ok(Message::RosterObserved(profile, id, completed, result)) => {
                    self.audits.remove(&profile);
                    if let Err(error) = daily::audit::observed(
                        &mut self.store,
                        &id,
                        completed,
                        *result,
                        self.runtime.now(),
                    ) {
                        worker_log(
                            &self.store,
                            &id,
                            "error",
                            &format!("基建复核结果写入失败：{error}"),
                        );
                    }
                }
                Ok(Message::SklandCheckinDone(profile, day, now, result)) => {
                    self.checkin_inflight.remove(&profile);
                    let log_channel = format!("profile:{profile}");
                    match &result {
                        Ok(outcome) => {
                            let _ = crate::skland_checkin::record_result(
                                &mut self.store,
                                &profile,
                                &day,
                                now,
                                Ok(outcome),
                            );
                            let ark_msg = if outcome.arknights.already_checked_in {
                                "明日方舟今日已签到".to_owned()
                            } else if outcome.arknights.awards.is_empty() {
                                "明日方舟签到成功".to_owned()
                            } else {
                                let awards: Vec<_> = outcome
                                    .arknights
                                    .awards
                                    .iter()
                                    .map(|a| format!("{} × {}", a.name, a.count))
                                    .collect();
                                format!("明日方舟签到成功：{}", awards.join("、"))
                            };
                            let ef_msg = match outcome.endfield.status.as_str() {
                                "already_checked_in" => "；终末地今日已签到".to_owned(),
                                "checked_in" => {
                                    if outcome.endfield.awards.is_empty() {
                                        "；终末地签到成功".to_owned()
                                    } else {
                                        let awards: Vec<_> = outcome
                                            .endfield
                                            .awards
                                            .iter()
                                            .map(|a| format!("{} × {}", a.name, a.count))
                                            .collect();
                                        format!("；终末地签到成功：{}", awards.join("、"))
                                    }
                                }
                                "no_account" => "（无终末地角色）".to_owned(),
                                _ => format!(
                                    "；终末地签到失败：{}",
                                    outcome.endfield.error.as_deref().unwrap_or("未知错误")
                                ),
                            };
                            let level = if outcome.endfield.status == "failed" {
                                "error"
                            } else {
                                "info"
                            };
                            let _ = self.store.append_log(&crate::logging::record(
                                &log_channel,
                                level,
                                "skland_checkin",
                                &format!("森空岛自动签到：{ark_msg}{ef_msg}。"),
                            ));
                        }
                        Err(err) => {
                            let _ = crate::skland_checkin::record_result(
                                &mut self.store,
                                &profile,
                                &day,
                                now,
                                Err(err),
                            );
                            let _ = self.store.append_log(&crate::logging::record(
                                &log_channel,
                                "error",
                                "skland_checkin",
                                &format!("森空岛自动签到失败：{err}"),
                            ));
                        }
                    }
                }
                Ok(Message::ArkGachaDone(profile, day, now, result)) => {
                    self.arkgacha_inflight.remove(&profile);
                    let log_channel = format!("profile:{profile}");
                    match &result {
                        Ok(outcome) => {
                            let _ = crate::arkgacha::record_result(
                                &mut self.store,
                                &profile,
                                &day,
                                now,
                                Ok(outcome),
                            );
                            let ef_msg = match outcome.endgacha.status.as_str() {
                                "uploaded" => format!(
                                    "；EndGacha 上传成功（queueId={}）",
                                    outcome.endgacha.queue_id.as_deref().unwrap_or("")
                                ),
                                "no_account" => "（无终末地角色）".to_owned(),
                                _ => format!(
                                    "；{}",
                                    outcome
                                        .endgacha
                                        .error
                                        .as_deref()
                                        .unwrap_or("EndGacha 上传失败")
                                ),
                            };
                            let level = if outcome.endgacha.status == "failed" {
                                "error"
                            } else {
                                "info"
                            };
                            let _ = self.store.append_log(&crate::logging::record(
                                &log_channel,
                                level,
                                "arkgacha",
                                &format!(
                                    "寻访记录自动上传：ArkGacha 成功（queueId={}）{ef_msg}。",
                                    outcome.arkgacha.queue_id
                                ),
                            ));
                        }
                        Err(err) => {
                            let _ = crate::arkgacha::record_result(
                                &mut self.store,
                                &profile,
                                &day,
                                now,
                                Err(err),
                            );
                            let _ = self.store.append_log(&crate::logging::record(
                                &log_channel,
                                "error",
                                "arkgacha",
                                &format!("ArkGacha 寻访记录自动上传失败：{err}"),
                            ));
                        }
                    }
                }
                Ok(Message::AccountObserved(id, result)) => self.account_observed(&id, result),
                Ok(Message::MaintenanceDone(id, result)) => self.maintenance_done(&id, *result),
                Ok(Message::MaintenanceBarrier(id, notice, deadline, reply)) => {
                    let allowed =
                        Instant::now() < deadline && self.maintenance_barrier(&id, *notice).is_ok();
                    let _ = reply.send(allowed);
                }
                Ok(Message::QueryDone(reply, result)) => {
                    self.queries = self.queries.saturating_sub(1);
                    let _ = reply.send(result);
                }
                Ok(Message::UnsubscribeLogs(id)) => {
                    self.log_subscribers.remove(&id);
                }
                Ok(Message::SubscribeLogs(id, reply)) => {
                    if self.log_subscribers.len() >= 8 {
                        let _ =
                            reply.send(Err(ApiError::new(Code::Busy, "too many log subscribers")));
                    } else {
                        let (sender, receiver) = mpsc::sync_channel(1);
                        if reply.send(Ok(receiver)).is_ok() {
                            self.log_subscribers.insert(id, sender);
                        }
                    }
                }
                Ok(Message::Unsubscribe(id)) => {
                    self.subscribers.remove(&id);
                }
                Ok(Message::Subscribe(id, after, reply)) => {
                    self.publish();
                    self.subscribers
                        .retain(|_, (_, alive)| alive.load(Ordering::Acquire));
                    let mut registered = None;
                    let result = (|| {
                        if self.subscribers.len() >= 8 {
                            return Err(ApiError::new(Code::Busy, "too many event subscribers"));
                        }
                        let backlog = self.store.events(after, 1000)?;
                        if backlog.last().is_some_and(|event| {
                            self.store
                                .events(event.sequence, 1)
                                .is_ok_and(|events| !events.is_empty())
                        }) {
                            return Err(ApiError::new(
                                Code::Conflict,
                                "event backlog exceeds budget; page event.list before subscribing",
                            ));
                        }
                        let (tx, rx) = mpsc::sync_channel(64);
                        let alive = Arc::new(AtomicBool::new(true));
                        registered = Some((id.clone(), tx, alive.clone()));
                        Ok(Subscription {
                            backlog,
                            receiver: rx,
                            id,
                            sender: self.sender.clone(),
                            alive,
                        })
                    })();
                    if reply.send(result).is_ok()
                        && let Some((id, tx, alive)) = registered
                    {
                        self.subscribers.insert(id, (tx, alive));
                    }
                }
                Ok(Message::Drain(force, restart)) => self.drain(force, restart),
                Err(mpsc::RecvTimeoutError::Disconnected) => self.drain(true, false),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            self.drain_if_store_failed();
            if self.emulator_startup.is_some() {
                timeout = None;
                continue;
            }
            if !self.store_failed {
                self.yield_before_admission();
                self.drain_if_store_failed();
            }
            self.tick();
            if !self.drain_if_store_failed() {
                self.reap_interrupted_jobs();
            }
            if !self.drain_if_store_failed() {
                self.release_completed_jobs();
            }
            self.drain_if_store_failed();
            self.resume_daily_handoffs();
            let evaluated_at = self.runtime.now();
            if !self.drain_if_store_failed() {
                self.schedule_background(evaluated_at);
                self.drain_if_store_failed();
            }
            self.publish();
            if self.draining
                && self.queries == 0
                && self.audits.is_empty()
                && self
                    .jobs
                    .values()
                    .all(|job| !job.preparing && job.worker.is_none())
            {
                break;
            }
            timeout = self.next_wake(evaluated_at);
        }
        if self.store_failed {
            return 1;
        }
        let _ = self.store.append_log(&crate::logging::record(
            "daemon",
            "info",
            "lifecycle",
            "守护进程已完成排空，正在退出。",
        ));
        if self.drain_if_store_failed() {
            1
        } else if self.restart {
            75
        } else {
            0
        }
    }
    pub(super) fn drain_if_store_failed(&mut self) -> bool {
        if !self.store_failed && self.store.write_failed() {
            self.store_failed = true;
            crate::daemon_log::report(
                &self.options.state_dir,
                format_args!("SQLite state write failed; forcing daemon drain before exit"),
            );
            self.drain(true, false);
        }
        self.store_failed
    }
    pub(super) fn drain(&mut self, force: bool, restart: bool) {
        if let Some(startup) = &self.emulator_startup {
            startup.cancel();
        }
        for cancel in self.audits.values() {
            cancel.cancel();
        }
        self.draining = true;
        self.restart = !self.store_failed && (self.restart || restart);
        self.force |= force;
        if force {
            for (id, job) in &mut self.jobs {
                if job.is_recovering() {
                    continue;
                }
                let _ = self.store.cancel(id);
                job.request_stop();
            }
        }
        let _ = self
            .store
            .event("daemon", json!({"draining":true,"restart":self.restart}));
    }
}
