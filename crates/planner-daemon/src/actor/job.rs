//! In-memory job ownership, worker state and recovery.
use super::maintenance_control::Ownership;
use crate::runtime::{ManagedWorker, Prepared};
use planner_core::state::{Status, Store};
use planner_runtime::{cancellation::Cancellation, core::TransportOutcome};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) enum JobKind {
    Static,
    Temporary(TemporaryExecution),
    Daily { occurrence_id: String },
    AccountObservation,
    Maintenance(Box<Ownership>),
}

impl JobKind {
    pub(super) fn temporary(&self) -> Option<&TemporaryExecution> {
        match self {
            Self::Temporary(execution) => Some(execution),
            _ => None,
        }
    }

    pub(super) fn occurrence(&self) -> Option<&str> {
        match self {
            Self::Daily { occurrence_id } => Some(occurrence_id),
            _ => None,
        }
    }

    pub(super) fn maintenance(&self) -> Option<&Ownership> {
        match self {
            Self::Maintenance(ownership) => Some(ownership),
            _ => None,
        }
    }

    pub(super) fn maintenance_mut(&mut self) -> Option<&mut Ownership> {
        match self {
            Self::Maintenance(ownership) => Some(ownership),
            _ => None,
        }
    }
}

enum Lifecycle {
    Active,
    Recovery { retry_at: Option<Instant> },
}

pub(super) struct Job {
    pub(super) kind: JobKind,
    lifecycle: Lifecycle,
    pub(super) cancel: Arc<Cancellation>,
    pub(super) prepared: Option<Prepared>,
    pub(super) worker: Option<Box<dyn ManagedWorker>>,
    pub(super) root: PathBuf,
    pub(super) preparing: bool,
    pub(super) admitted: bool,
    pub(super) denied: bool,
    pub(super) cancel_at: Option<Instant>,
    pub(super) started: Instant,
    pub(super) startup_stalled: bool,
    pub(super) mumu_identity_unavailable: bool,
    pub(super) termination_requested: bool,
    pub(super) active_run: Option<crate::logging::ActiveRun>,
    pub(super) finalization: Option<Finalization>,
}

impl Job {
    pub(super) fn preparing(root: PathBuf, kind: JobKind) -> Self {
        Self {
            kind,
            lifecycle: Lifecycle::Active,
            cancel: Arc::new(Cancellation::new()),
            prepared: None,
            worker: None,
            root,
            preparing: true,
            admitted: false,
            denied: false,
            cancel_at: None,
            started: Instant::now(),
            startup_stalled: false,
            mumu_identity_unavailable: false,
            termination_requested: false,
            active_run: None,
            finalization: None,
        }
    }

    pub(super) fn recovering(root: PathBuf, kind: JobKind, prepared: Option<Prepared>) -> Self {
        let mut job = Self::preparing(root, kind);
        job.preparing = false;
        job.prepared = prepared;
        job.require_recovery();
        job
    }

    pub(super) fn is_recovering(&self) -> bool {
        matches!(self.lifecycle, Lifecycle::Recovery { .. })
    }

    pub(super) fn require_recovery(&mut self) {
        if !self.is_recovering() {
            self.lifecycle = Lifecycle::Recovery { retry_at: None };
        }
    }

    pub(super) fn recovery_wait(&self, now: Instant) -> Option<Duration> {
        let Lifecycle::Recovery { retry_at } = self.lifecycle else {
            return None;
        };
        (!self.preparing
            && self.worker.is_none()
            && matches!(self.kind, JobKind::Daily { .. } | JobKind::Temporary(_)))
        .then(|| retry_at.map_or(Duration::ZERO, |at| at.saturating_duration_since(now)))
    }

    pub(super) fn defer_recovery(&mut self) {
        if let Lifecycle::Recovery { retry_at } = &mut self.lifecycle {
            // Retry an actual failure to obtain or persist exit evidence.
            *retry_at = Some(Instant::now() + Duration::from_secs(30));
        }
    }

    pub(super) fn request_stop(&mut self) {
        self.cancel.cancel();
        if let Some(worker) = self.worker.as_mut() {
            let _ = worker.cancel();
            self.cancel_at.get_or_insert(Instant::now());
        }
    }
}

pub(super) const WORKER_EXIT_GRACE: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct TemporaryExecution {
    pub(super) yielded_to: Option<String>,
}

pub(super) struct Finalization {
    pub(super) began: Instant,
    pub(super) outcome: TransportOutcome,
    pub(super) termination_requested: bool,
}

pub(super) fn worker_log(store: &Store, id: &str, level: &str, message: &str) {
    let channel = store
        .get(id)
        .ok()
        .flatten()
        .and_then(|op| op.request.profile)
        .map_or_else(|| "daemon".into(), |profile| format!("profile:{profile}"));
    let _ = store.append_log(&crate::logging::record(
        &channel,
        level,
        "finalization",
        message,
    ));
}

pub(super) fn finish_static(
    store: &mut Store,
    id: &str,
    job: &Job,
    status: Status,
    mut result: Option<Value>,
    error: Option<&str>,
    now: i64,
) -> planner_core::Result<()> {
    let Some(temporary) = job.kind.temporary() else {
        store.finish_at(id, status, result, error.map(str::to_owned), now)?;
        return Ok(());
    };
    if status == Status::Cancelled
        && let Some(schedule) = &temporary.yielded_to
    {
        result.get_or_insert_with(|| json!({}))["yielded_to_schedule"] = json!(schedule);
    }
    let mut operation = store
        .get(id)?
        .ok_or_else(|| planner_core::Error::NotFound(id.into()))?;
    let expected = operation.status;
    if expected.terminal() {
        return Ok(());
    }
    let alert = if status == Status::Failed {
        let emulator = store
            .fact("execution", id)?
            .map(|fact| fact.value["emulator_name"].clone());
        Some((
            "alert",
            json!({
                "kind":"temporary_execution_failed", "profile":operation.request.profile,
                "operation_id":id, "emulator":emulator, "reason":error.unwrap_or("Core task failed"),
            }),
        ))
    } else {
        None
    };
    operation.status = status;
    operation.result = result;
    operation.error = error.map(str::to_owned);
    store.commit_control(
        &[],
        &[planner_core::state::OperationChange {
            operation,
            expected: Some(expected),
            at: now,
        }],
        alert.as_slice(),
    )
}

pub(super) fn yield_temporary(store: &mut Store, id: &str, job: &mut Job, schedule: &str) {
    if job.is_recovering()
        || job.cancel.is_cancelled()
        || job.finalization.is_some()
        || job.termination_requested
    {
        return;
    }
    let JobKind::Temporary(task) = &mut job.kind else {
        return;
    };
    let Some(mut fact) = store.fact("execution", id).ok().flatten() else {
        return;
    };
    fact.value["yielded_to_schedule"] = json!(schedule);
    if store
        .put_fact("execution", id, Some(fact.version), fact.value)
        .is_err()
    {
        worker_log(
            store,
            id,
            "error",
            "无法记录临时任务让位，模拟器仍由临时任务占用。",
        );
        return;
    }
    task.yielded_to = Some(schedule.to_owned());
    job.request_stop();
    worker_log(store, id, "info", "临时任务正在停止，为日程让出模拟器。");
}
