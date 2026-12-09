//! Yield, stop or recover daily work and its owning attempt.
use super::fault;
use super::model::{Intent, Occurrence, Phase};
use super::storage::{
    ACTIVE, OCC, active_rows, change, commit, compact, get, live_rows, occurrence_change, op_change,
};
use crate::Result;
use crate::protocol::{ApiError, Code};
use planner_core::state::{Operation, OperationChange, Status, Store};
use serde_json::json;

pub(crate) fn yield_to_schedule(store: &mut Store, id: &str, label: &str) -> Result<bool> {
    let mut row = get(store, id)?.ok_or("daily occurrence missing")?;
    if !row.preemptible || !matches!(row.phase, Phase::Preparing | Phase::Running) {
        return Ok(false);
    }
    if row.yielded_to_schedule.is_none() {
        row.yielded_to_schedule = Some(label.into());
        row.state_version += 1;
        commit(
            store,
            &[occurrence_change(store, &row)?],
            &[],
            &[("daily", row.view())],
        )?;
    }
    Ok(true)
}
pub fn cancel(store: &mut Store, operation_id: &str, now: i64) -> Result<Option<String>> {
    let operation = store.get(operation_id)?.ok_or("operation missing")?;
    if !matches!(
        operation.request.action.as_str(),
        "daily.run" | "daily.retry"
    ) {
        return Ok(None);
    }
    if operation.status.terminal() {
        return Ok(None);
    }
    let row = active_rows(store)?
        .into_iter()
        .find(|r| r.operation_id.as_deref() == Some(operation_id))
        .ok_or("temporary occurrence missing")?;
    cancel_row(store, row, Some(operation), now)
}

pub(crate) fn stop(
    store: &mut Store,
    profile: &str,
    occurrence_id: &str,
    now: i64,
) -> std::result::Result<Option<String>, ApiError> {
    let row = get(store, occurrence_id)
        .map_err(|_| fault())?
        .filter(|row| row.profile == profile)
        .ok_or_else(|| ApiError::new(Code::NotFound, "未找到该账号的这次日程。"))?;
    if row.phase.terminal() {
        return Ok(None);
    }
    if row.phase == Phase::RecoveryRequired {
        return Err(ApiError::new(
            Code::Conflict,
            "执行归属待恢复，无法安全停止。",
        ));
    }
    let parent = row
        .operation_id
        .as_deref()
        .map(|id| store.get(id)?.ok_or_else(fault))
        .transpose()?;
    cancel_row(store, row, parent, now).map_err(|_| fault())
}

pub(super) fn stop_requested(store: &Store, attempt_id: Option<&str>) -> Result<bool> {
    Ok(attempt_id
        .map(|id| store.get(id))
        .transpose()?
        .flatten()
        .is_some_and(|operation| operation.cancel_requested))
}

pub(super) fn cancel_row(
    store: &mut Store,
    mut row: Occurrence,
    parent: Option<Operation>,
    now: i64,
) -> Result<Option<String>> {
    if row.phase == Phase::RecoveryRequired {
        return Err("unknown daily work cannot be cancelled automatically".into());
    }
    if row.phase.terminal() {
        return Ok(row.attempt_id);
    }
    let mut operations = Vec::new();
    let waiting = matches!(
        row.phase,
        Phase::Pending | Phase::RetryWaiting | Phase::AwaitingAudit
    );
    if waiting {
        row.phase = Phase::Cancelled;
        row.finished_at = Some(now);
        row.reason = Some("daily cancelled before further work".into());
    }
    let mut target = None;
    if !waiting {
        let attempt = row.attempt_id.as_deref().ok_or("daily attempt missing")?;
        let mut child = store
            .get(attempt)?
            .ok_or("daily attempt operation missing")?;
        let expected = child.status;
        child.cancel_requested = true;
        operations.push(OperationChange {
            operation: child,
            expected: Some(expected),
            at: now,
        });
        target = row.attempt_id.clone();
    }
    if let Some(mut parent) = parent {
        let expected = parent.status;
        parent.cancel_requested = true;
        if waiting {
            parent.status = Status::Cancelled;
            parent.result = Some(row.view());
        }
        operations.push(OperationChange {
            operation: parent,
            expected: Some(expected),
            at: now,
        });
    }
    commit(store, &[occurrence_change(store, &row)?], &operations, &[])?;
    Ok(target)
}
pub fn recover(store: &mut Store, now: i64) -> Result<()> {
    compact(store)?;
    let mut changes = Vec::new();
    let mut operations = Vec::new();
    for mut row in live_rows(store)? {
        if !row.phase.terminal() && store.fact(ACTIVE, &row.id)?.is_none() {
            changes.push(occurrence_change(store, &row)?);
        }
        if matches!(row.phase, Phase::Preparing | Phase::Running) {
            row.phase = Phase::RecoveryRequired;
            row.reason = Some("daemon stopped during daily execution; no automatic replay".into());
            if let Some(attempt) = row.attempts.last_mut() {
                attempt.status = Phase::RecoveryRequired;
                attempt.reason = row.reason.clone();
            }
            changes.retain(|change| change.namespace != OCC || change.key != row.id);
            changes.push(occurrence_change(store, &row)?);
            if let Some(id) = &row.operation_id
                && let Some(op) = store.get(id)?
                && !op.status.terminal()
            {
                operations.push(op_change(
                    store,
                    now,
                    id,
                    Status::RecoveryRequired,
                    Some(row.view()),
                    row.reason.clone(),
                )?);
            }
        }
    }
    for (profile, fact) in store.facts("daily.intent")? {
        let mut value: Intent = serde_json::from_value(fact.value)?;
        if value.status == "applying" {
            value.status = "uncertain".into();
            changes.push(change(store, "daily.intent", &profile, json!(value))?);
        }
    }
    if !changes.is_empty() {
        commit(store, &changes, &operations, &[])?;
    }
    Ok(())
}

/// Startup has matched the old attempt's persisted PID/creation time and
/// confirmed that process is gone. Preserve its evidence and end this run.
pub fn recovered_after_exit(store: &mut Store, id: &str, attempt: &str, now: i64) -> Result<()> {
    let mut row = get(store, id)?.ok_or("daily occurrence missing")?;
    if !matches!(
        row.phase,
        Phase::Preparing | Phase::Running | Phase::RecoveryRequired
    ) || row.attempt_id.as_deref() != Some(attempt)
    {
        return Err("recovered attempt no longer owns occurrence".into());
    }
    let (phase, status, reason) = if let Some(reason) = yielded_reason(&row) {
        (Phase::Cancelled, Status::Cancelled, reason)
    } else {
        (
            Phase::Failed,
            Status::Failed,
            "previous executor exited; interrupted daily ended without replay".into(),
        )
    };
    row.phase = phase;
    row.finished_at = Some(now);
    row.reason = Some(reason);
    if let Some(last) = row.attempts.last_mut() {
        last.status = phase;
        last.finished_at = Some(now);
        last.reason = row.reason.clone();
    }
    let mut operations = vec![op_change(
        store,
        now,
        attempt,
        status,
        store.get(attempt)?.and_then(|op| op.result),
        row.reason.clone(),
    )?];
    if let Some(parent) = &row.operation_id {
        operations.push(op_change(
            store,
            now,
            parent,
            status,
            Some(row.view()),
            row.reason.clone(),
        )?);
    }
    let mut events = vec![("daily", row.view())];
    if phase == Phase::Failed {
        events.push(("alert", json!({"kind":"daily_failed","profile":row.profile,"occurrence_id":id,"attempt_id":attempt,"reason":row.reason,"at":now})));
    }
    commit(
        store,
        &[occurrence_change(store, &row)?],
        &operations,
        &events,
    )
}

pub(super) fn yielded_reason(row: &Occurrence) -> Option<String> {
    row.yielded_to_schedule
        .as_ref()
        .map(|label| format!("yielded to scheduled work: {label}"))
}
