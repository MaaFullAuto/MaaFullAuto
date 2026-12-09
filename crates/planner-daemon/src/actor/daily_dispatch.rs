//! Schedule daily attempts and audits, including temporary-work handoffs.
use super::job::{Job, JobKind, worker_log, yield_temporary};
use super::{Actor, Message, wake_actor};
use crate::daily::{DailyFailure, FailureKind, Phase};
use crate::runtime::{Binding, Prepared};
use crate::{Result, daily, random_id};
use planner_core::state::Store;
use planner_runtime::cancellation::Cancellation;
use serde_json::json;
use std::fs;
use std::sync::Arc;
use std::time::Instant;

pub(super) fn schedule_label(row: &daily::Occurrence) -> &str {
    row.definition
        .schedule
        .timetable
        .as_ref()
        .map_or(row.schedule_id.as_str(), |entry| entry.id.as_str())
}

fn yield_job_to_daily(store: &mut Store, id: &str, job: &mut Job, due: &daily::Occurrence) {
    if job.kind.temporary().is_some() {
        yield_temporary(store, id, job, schedule_label(due));
    } else if !due.preemptible
        && !job.is_recovering()
        && !job.cancel.is_cancelled()
        && let Some(owner) = job.kind.occurrence()
        && daily::yield_to_schedule(store, owner, schedule_label(due)).unwrap_or(false)
    {
        job.request_stop();
    }
}

impl Actor {
    pub(super) fn schedule_audits(&mut self, now: i64) -> Result<()> {
        use daily::audit::AuditStatus;
        if self.draining {
            return Ok(());
        }
        let Some(snapshot) = self.snapshot.as_ref() else {
            return Ok(());
        };
        let mut rows = daily::active_rows(&self.store)?;
        for row in &mut rows {
            if !daily::audit::supersede(&mut self.store, row, now)? {
                daily::audit::expire(&mut self.store, row, now)?;
            }
        }
        let devices = rows
            .iter()
            .filter(|r| {
                r.audit.as_ref().is_some_and(|a| {
                    matches!(a.status, AuditStatus::Mismatch | AuditStatus::Retrying)
                }) && r.expires_at > now
            })
            .map(daily::queue::device)
            .collect::<std::collections::BTreeSet<_>>();
        for row in &rows {
            if row.phase != daily::Phase::Running
                || !devices.contains(&daily::queue::device(row))
                || !row.can_yield_to_base_repair()
            {
                continue;
            }
            if let Some(job) = row.attempt_id.as_ref().and_then(|id| self.jobs.get_mut(id))
                && job.admitted
                && !job.cancel.should_yield()
                && job.finalization.is_none()
                && let Some(worker) = job.worker.as_mut()
            {
                worker.request_yield()?;
                job.cancel.request_yield();
            }
        }
        for mut row in rows {
            if row.expires_at <= now
                && matches!(
                    row.phase,
                    daily::Phase::Pending | daily::Phase::RetryWaiting
                )
                || row.phase.terminal()
                || self.audits.contains_key(&row.profile)
                || !row.shared_binding_current(snapshot)
            {
                continue;
            }
            if !daily::audit::claim(&mut self.store, &mut row, now)? {
                continue;
            }
            let mut snapshot = snapshot.clone();
            if let Some(frozen) = &row.definition.profile {
                snapshot.config.profiles = vec![frozen.clone()];
            }
            let runtime = self.runtime.clone();
            let sender = self.sender.clone();
            let cancel = Arc::new(Cancellation::new());
            self.audits.insert(row.profile.clone(), cancel.clone());
            let completed = row.audit.as_ref().unwrap().completed_ms;
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    runtime.audit_account(&snapshot, &row.profile, &cancel)
                }))
                .map_err(|_| "audit thread failed".to_owned())
                .and_then(|r| r.map_err(|e| e.to_string()));
                let _ = sender.send(Message::RosterObserved(
                    row.profile,
                    row.id,
                    completed,
                    Box::new(result),
                ));
            });
        }
        Ok(())
    }

    fn due_daily(&mut self, now: i64) -> Result<Vec<daily::Occurrence>> {
        let snapshot = self.snapshot.as_ref();
        daily::advance_with_paths(
            &mut self.store,
            snapshot,
            &self.options.config,
            &self.options.state_dir,
            now,
        )?;
        let (rows, expired) = daily::due_with_expiry(
            &mut self.store,
            snapshot,
            now,
            self.draining,
            self.maintenance,
        )?;
        if expired {
            wake_actor(&self.sender)();
        }
        Ok(rows)
    }

    pub(super) fn yield_before_admission(&mut self) {
        if !self.runtime.daily_available()
            || !self.jobs.values().any(|job| {
                !job.admitted
                    && !job.cancel.is_cancelled()
                    && (job.kind.temporary().is_some() && job.worker.is_some()
                        || job.kind.occurrence().is_some_and(|id| {
                            daily::get(&self.store, id)
                                .ok()
                                .flatten()
                                .is_some_and(|row| row.preemptible)
                        }))
            })
        {
            return;
        }
        if let Ok(rows) = self.due_daily(self.runtime.now()) {
            for row in rows {
                if !self.resource_pending(&row.profile).unwrap_or(true) {
                    self.yield_to_daily(&row, &daily::queue::device(&row), true);
                }
            }
        }
    }

    pub(super) fn schedule_daily(&mut self, now: i64) {
        let Ok(rows) = self.due_daily(now) else {
            return;
        };
        if !self.runtime.daily_available() {
            return;
        }
        for row in rows {
            let Some(mut snapshot) = self.snapshot.clone() else {
                continue;
            };
            if let Some(profile) = &row.definition.profile {
                snapshot.config.profiles = vec![profile.clone()];
            }
            snapshot.config.schedules = vec![row.definition.schedule.clone()];
            snapshot.config.queues.clear();
            let Some(profile) = snapshot
                .config
                .profiles
                .iter()
                .find(|profile| profile.name == row.profile)
            else {
                continue;
            };
            let emulator_name = profile.emulator_name().to_owned();
            let emulator = planner_runtime::mumu::name_key(&emulator_name);
            if self.resource_pending(&row.profile).unwrap_or(true) {
                continue;
            }
            if self.maintenance_conflict(
                std::slice::from_ref(&row.profile),
                std::slice::from_ref(&emulator),
                false,
            ) {
                self.yield_to_daily(&row, &emulator, false);
                continue;
            }
            if self.maintenance_pending
                || self
                    .jobs
                    .values()
                    .filter(|job| !job.is_recovering())
                    .count()
                    >= 4
            {
                continue;
            }
            let id = random_id();
            let root = crate::retention::work_root(&self.options.state_dir, &id);
            if fs::create_dir_all(&root).is_err() {
                continue;
            }
            let freeze_parent =
                crate::retention::daily_inputs_root(&self.options.state_dir, &row.id);
            let freeze_root = freeze_parent.join(&id);
            let binding = Binding {
                activity_lifetimes: vec![],
                asset_dependencies: Vec::new(),
                executor_request: None,
                business_manifest: Vec::new(),
                activity_scope: Vec::new(),
                diagnostics: Vec::new(),
                profile: row.profile.clone(),
                emulator_name,
                dependencies: Vec::new(),
                spec: None,
            };
            let request =
                match daily::begin(&mut self.store, &row, &id, &binding, &freeze_root, now) {
                    Ok(request) => request,
                    Err(_) => {
                        let _ = fs::remove_dir_all(&root);
                        let _ = fs::remove_dir_all(&freeze_root);
                        let _ = fs::remove_dir(&freeze_parent);
                        continue;
                    }
                };
            let job = Job::preparing(
                root.clone(),
                JobKind::Daily {
                    occurrence_id: row.id,
                },
            );
            let cancel = job.cancel.clone();
            self.jobs.insert(id.clone(), job);
            let runtime = self.runtime.clone();
            let sender = self.sender.clone();
            std::thread::spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let log_sender = sender.clone();
                    runtime.prepare_daily_logged(
                        &request,
                        &snapshot,
                        &root,
                        &cancel,
                        &move |record| {
                            let _ = log_sender.send(Message::Log(record));
                        },
                    )
                }))
                .unwrap_or(Err(DailyFailure {
                    kind: FailureKind::Preparation,
                }));
                let _ = sender.send(Message::DailyPrepared(id, Box::new(result)));
            });
        }
    }

    fn yield_to_daily(&mut self, row: &daily::Occurrence, emulator: &str, before_admission: bool) {
        for (id, job) in &mut self.jobs {
            if (job.kind.temporary().is_none() && job.kind.occurrence().is_none())
                || (before_admission && job.admitted)
            {
                continue;
            }
            let Some(fact) = self.store.fact("execution", id).ok().flatten() else {
                continue;
            };
            if fact.value["profile"] != row.profile
                && fact.value["emulator_name"]
                    .as_str()
                    .is_none_or(|name| planner_runtime::mumu::name_key(name) != emulator)
            {
                continue;
            }
            yield_job_to_daily(&mut self.store, id, job, row);
        }
    }

    pub(super) fn resume_daily_handoffs(&mut self) {
        let now = self.runtime.now();
        let ready: Vec<_> = self
            .waiting_for_handoff
            .iter()
            .filter(|(id, (prepared, expires))| {
                let cancelled = self
                    .jobs
                    .get(*id)
                    .is_none_or(|job| job.cancel.is_cancelled());
                cancelled
                    || now >= *expires
                    || prepared
                        .binding
                        .spec
                        .as_ref()
                        .is_none_or(|spec| !self.observed_collision(id, spec))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ready {
            if let Some((prepared, expires)) = self.waiting_for_handoff.remove(&id) {
                self.daily_prepared(
                    &id,
                    if now >= expires {
                        Err(DailyFailure {
                            kind: FailureKind::Expired,
                        })
                    } else {
                        Ok(prepared)
                    },
                );
            }
        }
    }

    pub(super) fn daily_prepared(
        &mut self,
        id: &str,
        result: std::result::Result<Prepared, DailyFailure>,
    ) {
        if let Ok(prepared) = &result
            && let Some(spec) = &prepared.binding.spec
            && let Some(row) = self
                .jobs
                .get(id)
                .filter(|job| !job.cancel.is_cancelled())
                .and_then(|job| job.kind.occurrence())
                .and_then(|occurrence| daily::get(&self.store, occurrence).ok().flatten())
            && self.runtime.now() < row.expires_at
        // A MuMu rename can hide a name conflict until both names resolve to the same instance.
        {
            let mut blocked = false;
            for (owner, job) in &mut self.jobs {
                if owner != id
                    && (job.kind.temporary().is_some() || job.kind.occurrence().is_some())
                    && job
                        .prepared
                        .as_ref()
                        .and_then(|p| p.binding.spec.as_ref())
                        .is_some_and(|other| spec.same_device(other))
                {
                    yield_job_to_daily(&mut self.store, owner, job, &row);
                    blocked = true;
                }
            }
            if blocked {
                self.waiting_for_handoff
                    .insert(id.to_owned(), (result.unwrap(), row.expires_at));
                return;
            }
        }
        let collision = result
            .as_ref()
            .ok()
            .and_then(|p| p.binding.spec.as_ref())
            .is_some_and(|spec| self.observed_collision(id, spec));
        let result = if collision {
            Err(DailyFailure {
                kind: FailureKind::Preparation,
            })
        } else {
            result
        };
        let Some(job) = self.jobs.get_mut(id) else {
            return;
        };
        let Some(occurrence) = job.kind.occurrence().map(str::to_owned) else {
            return;
        };
        job.preparing = false;
        let result = if job.cancel.is_cancelled() {
            Err(DailyFailure {
                kind: FailureKind::Cancelled,
            })
        } else {
            result
        };
        match result {
            Err(failure) => {
                match daily::preparation_failed(
                    &mut self.store,
                    &occurrence,
                    id,
                    &failure,
                    self.runtime.now(),
                ) {
                    Ok(Phase::RecoveryRequired) => {
                        job.require_recovery();
                    }
                    Ok(phase) => {
                        if phase == Phase::NotRunning {
                            worker_log(
                                &self.store,
                                id,
                                "warning",
                                "模拟器未运行，本次日程已停止。请手动打开模拟器，或重启 daemon 以启动已绑定的实例。",
                            );
                        }
                        self.jobs.remove(id);
                        let preserve = matches!(phase, Phase::Failed | Phase::RetryWaiting);
                        self.finalize_job_work(
                            id,
                            None,
                            if preserve { "failed" } else { "stopped" },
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
                        job.require_recovery();
                        let _ = self
                            .store
                            .quarantine(id, "daily preparation result persistence failed");
                    }
                }
            }
            Ok(mut prepared) => {
                if daily::prepared(
                    &mut self.store,
                    &occurrence,
                    id,
                    &prepared.binding,
                    prepared.initial_report.is_some()
                        || prepared.binding.executor_request.is_some()
                        || !prepared.binding.business_manifest.is_empty(),
                    self.runtime.now(),
                )
                .is_err()
                {
                    job.prepared = Some(prepared);
                    job.require_recovery();
                    let _ = self
                        .store
                        .quarantine(id, "daily dependencies could not be persisted");
                    return;
                }
                if let Some(report) = prepared.initial_report.take() {
                    job.prepared = Some(prepared);
                    match daily::finished(
                        &mut self.store,
                        &occurrence,
                        id,
                        &report,
                        None,
                        self.runtime.now(),
                    ) {
                        Ok(Phase::RecoveryRequired) => job.require_recovery(),
                        Ok(phase) => {
                            self.jobs.remove(id);
                            let preserve = matches!(phase, Phase::Failed | Phase::RetryWaiting);
                            self.finalize_job_work(
                                id,
                                None,
                                if preserve { "failed" } else { "succeeded" },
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
                            job.require_recovery();
                            let _ = self
                                .store
                                .quarantine(id, "daily initial result persistence failed");
                        }
                    }
                    return;
                }
                job.prepared = Some(prepared);
                match self
                    .runtime
                    .start_daily(job.prepared.as_ref().unwrap(), &job.root)
                {
                    Ok(mut worker) => {
                        worker.set_wake(wake_actor(&self.sender));
                        job.worker = Some(worker);
                        job.started = Instant::now();
                    }
                    Err(_) => {
                        if daily::preparation_failed(
                            &mut self.store,
                            &occurrence,
                            id,
                            &DailyFailure {
                                kind: FailureKind::Preparation,
                            },
                            self.runtime.now(),
                        )
                        .is_ok()
                        {
                            self.jobs.remove(id);
                            self.finalize_job_work(
                                id,
                                None,
                                "failed",
                                true,
                                Some(json!({
                                    "operation_id": id,
                                    "occurrence_id": occurrence,
                                    "reason": "daily worker failed to start",
                                })),
                            );
                        }
                    }
                }
            }
        }
    }
}
