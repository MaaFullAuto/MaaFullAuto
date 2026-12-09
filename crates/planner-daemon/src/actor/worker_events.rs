//! Drive workers and settle outcomes after confirmed process exit.
use super::Actor;
use super::job::{Finalization, WORKER_EXIT_GRACE, finish_static, worker_log};
use crate::daily::{DailyFailure, FailureKind, Phase};
use crate::{Result, daily};
use planner_core::state::Status;
use planner_runtime::core::{StartupNotice, TransportOutcome};
use planner_runtime::worker::Event as WorkerEvent;
use serde_json::json;
use std::time::{Duration, Instant};

impl Actor {
    pub(super) fn tick(&mut self) {
        let ids: Vec<_> = self.jobs.keys().cloned().collect();
        for id in ids {
            let Some(job) = self.jobs.get_mut(&id) else {
                continue;
            };
            let Some(worker) = job.worker.as_mut() else {
                continue;
            };
            let mut bad = job.termination_requested;
            match worker.poll() {
                Ok(events) => {
                    for event in events {
                        if matches!(event, WorkerEvent::Running)
                            && job.admitted
                            && job.active_run.is_none()
                            && let Some(prepared) = &job.prepared
                        {
                            let daily = job
                                .kind
                                .occurrence()
                                .and_then(|id| daily::get(&self.store, id).ok().flatten());
                            job.active_run = Some(crate::logging::ActiveRun::start(
                                &self.store,
                                &prepared.binding,
                                daily.as_ref(),
                                self.runtime.now(),
                            ));
                        }
                        if let WorkerEvent::TaskChanged { task } = &event
                            && let Some(run) = &mut job.active_run
                            && !run.finishing
                        {
                            run.task_changed(&self.store, *task, self.runtime.now());
                        }
                        let outcome = match &event {
                            WorkerEvent::Result { report } => Some(report.outcome.clone()),
                            WorkerEvent::Failure { .. } => Some(TransportOutcome::CoreError),
                            _ => None,
                        };
                        if let Some(outcome) = outcome
                            && job.finalization.is_none()
                        {
                            let error_message = match outcome {
                                TransportOutcome::CoreError => {
                                    Some("执行器已报告错误，正在等待进程退出。")
                                }
                                TransportOutcome::TimedOut => {
                                    Some("执行器已报告超时，正在等待进程退出。")
                                }
                                _ => None,
                            };
                            job.finalization = Some(Finalization {
                                began: Instant::now(),
                                outcome,
                                termination_requested: false,
                            });
                            if let Some(run) = &mut job.active_run {
                                run.finishing = true;
                                run.task_changed(&self.store, None, self.runtime.now());
                            }
                            job.startup_stalled = false;
                            worker.close_control();
                            if let Some(message) = error_message {
                                worker_log(&self.store, &id, "error", message);
                            }
                        }
                        if matches!(event, WorkerEvent::MuMuIdentityUnavailable)
                            && job.admitted
                            && !job.mumu_identity_unavailable
                            && let Ok(Some(operation)) = self.store.get(&id)
                        {
                            job.mumu_identity_unavailable = true;
                            let channel = operation.request.profile.as_ref().map_or_else(
                                || "daemon".into(),
                                |profile| format!("profile:{profile}"),
                            );
                            let _ = self.store.append_log(&crate::logging::record(
                                &channel,
                                "error",
                                "execution",
                                "连续检查仍无法验证 MuMu 实例的 Windows 进程归属，执行器已中止本次任务。",));
                        }
                        if let WorkerEvent::InfrastCompleted {
                            business_id,
                            completed_ms,
                            room_confirmed_ms,
                        } = &event
                            && job.admitted
                            && let Some(occurrence) = job.kind.occurrence()
                            && let Err(error) = daily::audit::completed(
                                &mut self.store,
                                occurrence,
                                &id,
                                business_id,
                                *completed_ms,
                                *room_confirmed_ms,
                                self.runtime.now(),
                            )
                        {
                            worker_log(
                                &self.store,
                                &id,
                                "error",
                                &format!("基建完成时间写入失败：{error}"),
                            );
                        }
                        if let WorkerEvent::Startup { notice } = &event
                            && job.admitted
                            && let Some(occurrence) = job.kind.occurrence()
                            && let Ok(Some(row)) = daily::get(&self.store, occurrence)
                        {
                            job.startup_stalled = *notice == StartupNotice::Stalled;
                            let log = match notice {
                                StartupNotice::Stalled => {
                                    Some(("warning", "StartUp 已 90 秒未推进到新的登录阶段。"))
                                }
                                StartupNotice::TimedOut => {
                                    Some(("error", "StartUp 超过 5 分钟，执行器已请求停止。"))
                                }
                                StartupNotice::Cleared => None,
                            };
                            if let Some((level, message)) = log {
                                let _ = self.store.append_log(&crate::logging::record(
                                    &format!("profile:{}", row.profile),
                                    level,
                                    "execution",
                                    message,
                                ));
                            }
                        }
                        if let WorkerEvent::Identity { pid, attempt_id } = &event {
                            let persisted = (|| -> Result<()> {
                                let identity = planner_runtime::worker::read_identity(
                                    &job.root.join("worker"),
                                    &id,
                                )?;
                                if *pid != identity.pid
                                    || attempt_id != &id
                                    || !crate::security::process_alive(
                                        identity.pid,
                                        &identity.created_at,
                                    )?
                                {
                                    return Err("worker process identity changed".into());
                                }
                                let previous = self.store.fact("worker", &id)?;
                                let value = json!(identity);
                                if previous.as_ref().is_some_and(|fact| fact.value != value) {
                                    return Err("worker identity is immutable".into());
                                }
                                self.store.put_fact(
                                    "worker",
                                    &id,
                                    previous.map(|fact| fact.version),
                                    value,
                                )?;
                                Ok(())
                            })();
                            if persisted.is_err() {
                                bad = true;
                            }
                        }
                        if matches!(event, WorkerEvent::Ready) {
                            let expired = self.store.get(&id).ok().flatten().is_none_or(|o| {
                                o.request
                                    .latest_start_at
                                    .is_some_and(|end| self.runtime.now() > end)
                            });
                            let allowed = !bad && !expired && !job.cancel.is_cancelled();
                            let allowed = if let Some(occurrence) = job.kind.occurrence() {
                                allowed
                                    && daily::dispatched(
                                        &mut self.store,
                                        occurrence,
                                        &id,
                                        self.runtime.now(),
                                        self.snapshot.as_ref(),
                                    )
                                    .unwrap_or(false)
                            } else {
                                allowed
                                    && (job.kind.temporary().is_some()
                                        || !self.snapshot.as_ref().is_some_and(|snapshot| {
                                            job.prepared.as_ref().is_some_and(|prepared| {
                                                snapshot.config.shared_emulator(
                                                    &prepared.binding.emulator_name,
                                                )
                                            })
                                        }))
                            };
                            if allowed {
                                if job.kind.occurrence().is_none()
                                    && self
                                        .store
                                        .transition_at(&id, Status::Running, self.runtime.now())
                                        .is_err()
                                {
                                    bad = true;
                                } else {
                                    job.admitted = true;
                                    if worker.admit(true).is_err() {
                                        bad = true;
                                    }
                                }
                            } else {
                                job.denied = true;
                                let _ = worker.admit(false);
                            }
                        }
                    }
                }
                Err(_) => bad = true,
            }
            if let Some(occurrence) = job.kind.occurrence() {
                let profile = daily::get(&self.store, occurrence)
                    .ok()
                    .flatten()
                    .map(|row| row.profile)
                    .unwrap_or_default();
                for signal in worker.daily_signals() {
                    match signal {
                        daily::Signal::IntentStart {
                            query_id,
                            intent_id,
                            business_id,
                        } => {
                            let allowed = daily::start_intent(
                                &mut self.store,
                                &profile,
                                &id,
                                &intent_id,
                                &business_id,
                            )
                            .unwrap_or(false);
                            if worker.intent_reply(&query_id, allowed).is_err() {
                                bad = true;
                            }
                        }
                        daily::Signal::ProductionApplied(report) => {
                            if daily::production_applied(&mut self.store, &profile, &id, &report)
                                .is_err()
                            {
                                bad = true;
                            }
                        }
                    }
                }
            }
            let timeout = job
                .prepared
                .as_ref()
                .and_then(|p| p.binding.spec.as_ref())
                .map_or(60, |s| s.execution_timeout_seconds + 60);
            if bad
                || job.finalization.is_none()
                    && (job.started.elapsed() >= Duration::from_secs(timeout)
                        || job
                            .cancel_at
                            .is_some_and(|t| t.elapsed() >= Duration::from_secs(30)))
            {
                if !job.termination_requested {
                    job.termination_requested = true;
                    let _ = worker.request_termination();
                }
                bad = true;
            }
            match worker.try_exit() {
                Ok(Some(success)) => {
                    let report = worker.report();
                    let valid = success
                        && !worker.failure()
                        && !bad
                        && !job
                            .finalization
                            .as_ref()
                            .is_some_and(|state| state.termination_requested);
                    job.finalization = None;
                    job.active_run = None;
                    if let Some(occurrence) = job.kind.occurrence().map(str::to_owned) {
                        let business = worker.business_report();
                        let result = if job.denied || !job.admitted {
                            let kind = if job.cancel.is_cancelled() {
                                FailureKind::Cancelled
                            } else if daily::get(&self.store, &occurrence)
                                .ok()
                                .flatten()
                                .is_some_and(|row| self.runtime.now() >= row.expires_at)
                            {
                                FailureKind::Expired
                            } else {
                                FailureKind::Preparation
                            };
                            daily::preparation_failed(
                                &mut self.store,
                                &occurrence,
                                &id,
                                &DailyFailure { kind },
                                self.runtime.now(),
                            )
                        } else {
                            let mut business = business.unwrap_or(daily::BusinessReport {
                                tasks: Vec::new(),
                                cancelled: false,
                                recovery_required: true,
                                orundum: None,
                                outcome: None,
                            });
                            if !valid {
                                business.recovery_required = true;
                            }
                            if job.cancel.is_cancelled()
                                && business.outcome.as_ref().is_some_and(|outcome| {
                                    outcome.status
                                        == planner_execution::ExecutionStatus::Disconnected
                                })
                            {
                                business.cancelled = true;
                            }
                            daily::finished_after_exit(
                                &mut self.store,
                                &occurrence,
                                &id,
                                &business,
                                report.as_ref(),
                                self.runtime.now(),
                            )
                        };
                        match result {
                            Ok(Phase::RecoveryRequired) => {
                                job.worker.take();
                                job.require_recovery();
                            }
                            Ok(phase) => {
                                self.jobs.remove(&id);
                                let preserve = matches!(phase, Phase::Failed | Phase::RetryWaiting);
                                let status_str = if preserve { "failed" } else { "succeeded" };
                                self.finalize_job_work(
                                    &id,
                                    None,
                                    status_str,
                                    preserve,
                                    preserve.then(|| {
                                        json!({
                                            "operation_id": id,
                                            "occurrence_id": occurrence,
                                            "phase": phase,
                                        })
                                    }),
                                );
                            }
                            Err(_) => {
                                job.worker.take();
                                job.require_recovery();
                                let _=self.store.quarantine(&id,"daily completion persistence/evidence failed; ownership retained");
                            }
                        }
                        continue;
                    }
                    let terminal = if job.denied || !job.admitted {
                        Some(if job.cancel.is_cancelled() {
                            Status::Cancelled
                        } else {
                            Status::Failed
                        })
                    } else if valid {
                        report.as_ref().map(|r| match r.outcome {
                            TransportOutcome::ChainsCompleted => Status::Succeeded,
                            TransportOutcome::Cancelled => Status::Cancelled,
                            TransportOutcome::CoreError | TransportOutcome::TimedOut => {
                                Status::Failed
                            }
                        })
                    } else {
                        None
                    };
                    let status = terminal.or_else(|| {
                        job.kind.temporary().map(|_| {
                            if job.cancel.is_cancelled() {
                                Status::Cancelled
                            } else {
                                Status::Failed
                            }
                        })
                    });
                    if let Some(status) = status {
                        let mut prepared_val = job.prepared.as_ref().map(|p| json!(&p.binding));
                        if let Some(value) = prepared_val.as_mut() {
                            planner_core::state::compact_prepared_value(value);
                        }
                        let result = json!({"transport":report,"business_verified":false,"prepared":prepared_val});
                        let error = if job.kind.temporary().is_none() || status != Status::Failed {
                            None
                        } else if job.denied || !job.admitted {
                            Some("worker did not pass admission")
                        } else if terminal.is_none() {
                            Some("worker exited without a verified result")
                        } else if report
                            .as_ref()
                            .is_some_and(|r| matches!(r.outcome, TransportOutcome::TimedOut))
                        {
                            Some("Core task timed out")
                        } else {
                            Some("Core task failed")
                        };
                        if finish_static(
                            &mut self.store,
                            &id,
                            job,
                            status,
                            Some(result),
                            error,
                            self.runtime.now(),
                        )
                        .is_ok()
                        {
                            self.jobs.remove(&id);
                            let preserve = status == Status::Failed;
                            self.finalize_job_work(
                                &id,
                                None,
                                if preserve { "failed" } else { "completed" },
                                preserve,
                                preserve.then(|| {
                                    json!({
                                        "operation_id": id,
                                        "status": status,
                                        "error": error,
                                    })
                                }),
                            );
                        } else if self.store.write_failed() {
                            job.worker.take();
                            job.require_recovery();
                        }
                    } else {
                        job.worker.take();
                        job.require_recovery();
                        let _=self.store.quarantine(&id,"worker exit has no trustworthy terminal evidence; resources remain isolated");
                    }
                }
                Ok(None) => {
                    if let Some(state) = &mut job.finalization
                        && !state.termination_requested
                        && state.began.elapsed() >= WORKER_EXIT_GRACE
                    {
                        state.termination_requested = true;
                        let message = if worker.request_termination().is_ok() {
                            "执行器报告结果后迟迟未退出，已请求强制结束，正在确认进程退出。"
                        } else {
                            "执行器报告结果后迟迟未退出，强制结束请求失败，仍保留模拟器占用。"
                        };
                        worker_log(&self.store, &id, "error", message);
                    }
                }
                Err(_) => {
                    // Keep polling a cleanup in progress, rather than abandoning a
                    // live worker in a permanent recovery state.
                    let _ = worker.request_termination();
                    if job.cancel_at.is_none() {
                        job.cancel_at = Some(Instant::now());
                        worker_log(
                            &self.store,
                            &id,
                            "error",
                            "无法查询执行器退出状态，已请求强制结束，将继续确认退出。",
                        );
                        let _ = self.store.event(
                            "alert",
                            json!({"kind":"executor_cleanup_pending","operation_id":id,
                                "profile":self.store.get(&id).ok().flatten().and_then(|op| op.request.profile)}),
                        );
                    }
                }
            }
        }
    }
}
