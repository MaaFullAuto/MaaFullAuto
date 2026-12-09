//! Daily state, indexed occurrence reads and atomic control writes.
use super::cancellation::stop_requested;
use super::model::{Occurrence, Phase};
use super::{api, compose};
use crate::Result;
use crate::protocol::{ApiError, Code};
use planner_core::state::{FactChange, Operation, OperationChange, Request, Status, Store};
use serde_json::{Value, json};

pub(super) const OCC: &str = "daily.occurrence";
pub(super) const ACTIVE: &str = "daily.active";
pub fn identity(schedule: &str, profile: &str, due: i64) -> String {
    format!(
        "daily-{}",
        planner_core::config::revision(
            &serde_json::to_vec(&(schedule, profile, due)).unwrap_or_default()
        )
    )
}
pub fn rows(store: &Store) -> Result<Vec<Occurrence>> {
    let mut values = live_rows(store)?;
    for (id, _) in store.facts("daily.history")? {
        if !values.iter().any(|row| row.id == id)
            && let Some(row) = get(store, &id)?
        {
            values.push(row);
        }
    }
    Ok(values)
}
pub(super) fn live_rows(store: &Store) -> Result<Vec<Occurrence>> {
    store
        .facts(OCC)?
        .into_iter()
        .map(|(_, fact)| Ok(serde_json::from_value(fact.value)?))
        .collect()
}
pub fn get(store: &Store, id: &str) -> Result<Option<Occurrence>> {
    if let Some(row) = store
        .fact(OCC, id)?
        .map(|fact| serde_json::from_value::<Occurrence>(fact.value))
        .transpose()?
    {
        return Ok(Some(row));
    }
    let Some(index) = store.fact("daily.history", id)? else {
        return Ok(None);
    };
    let operation = store
        .get(
            index.value["operation_id"]
                .as_str()
                .ok_or("daily history pointer invalid")?,
        )?
        .ok_or("daily history operation missing")?;
    let row: Occurrence = serde_json::from_value(
        operation.result.ok_or("daily history has no result")?["daily_archive"].clone(),
    )?;
    if row.id != id || !row.phase.terminal() {
        return Err("daily history identity/phase mismatch".into());
    }
    Ok(Some(row))
}
/// Recover a qualifying completion when upgrading an existing state directory.
pub(crate) fn prior_maintenance_exemption(
    store: &Store,
    now: i64,
    today: &str,
) -> Result<Option<Value>> {
    let receipt = |row: Occurrence| {
        row.maintenance_exemption()
            .filter(|value| value["day"] == today && row.finished_at.is_some_and(|at| at <= now))
    };
    if let Some(value) = live_rows(store)?.into_iter().find_map(receipt) {
        return Ok(Some(value));
    }
    for (id, index) in store.facts("daily.history")? {
        let operation = index.value["operation_id"]
            .as_str()
            .ok_or("daily history pointer invalid")?;
        let clock = store.fact("operation.clock", operation)?;
        if clock
            .as_ref()
            .and_then(|f| f.value["finished_at"].as_i64())
            .is_some_and(|at| !(now.saturating_sub(86400)..=now).contains(&at))
        {
            continue;
        }
        if let Some(value) = get(store, &id)?.and_then(receipt) {
            return Ok(Some(value));
        }
    }
    Ok(None)
}
pub(crate) fn active_rows(store: &Store) -> Result<Vec<Occurrence>> {
    store
        .facts(ACTIVE)?
        .into_iter()
        .map(|(id, _)| get(store, &id)?.ok_or_else(|| "active daily occurrence is missing".into()))
        .collect()
}
pub(crate) fn account_runs(store: &Store, profile: &str) -> Result<Vec<Value>> {
    let mut runs = Vec::new();
    for (id, fact) in store.facts(ACTIVE)? {
        if fact.value["profile"] != profile {
            continue;
        }
        if let Some(row) = get(store, &id)? {
            let stopping = matches!(row.phase, Phase::Preparing | Phase::Running)
                && stop_requested(store, row.attempt_id.as_deref())?;
            runs.push(json!({"occurrenceId":id,"profile":row.profile,"scheduleId":row.schedule_id,
                "timetableId":row.definition.schedule.timetable.as_ref().map(|t|&t.id),
                "schemeId":row.definition.scheme_name(),
                "phase":row.phase,"round":row.round.name(),"queue":row.queue,"retryNumber":row.retry_number,"dueAt":row.due_at,"attemptId":row.attempt_id,"source":row.source,"stopping":stopping}));
        }
    }
    Ok(runs)
}

/// Maintain the dispatch index in the exact control transaction. Terminal rows
/// remain queryable, but the scheduler never deserializes their payloads.
pub(super) fn commit(
    store: &mut Store,
    facts: &[FactChange],
    operations: &[OperationChange],
    events: &[(&str, Value)],
) -> Result<()> {
    let mut changes = facts.to_vec();
    let mut operations = operations.to_vec();
    let mut admitted = Vec::new();
    for fact in facts.iter().filter(|fact| fact.namespace == OCC) {
        let row = fact
            .value
            .as_ref()
            .map(|value| serde_json::from_value::<Occurrence>(value.clone()))
            .transpose()?;
        let old = store.fact(ACTIVE, &fact.key)?;
        let value = row
            .as_ref()
            .filter(|row| !row.phase.terminal())
            .map(|row| json!({"profile":row.profile,"phase":row.phase}));
        if value.is_some() || old.is_some() {
            changes.push(FactChange {
                namespace: ACTIVE.into(),
                key: fact.key.clone(),
                expected: old.map(|old| old.version),
                value,
            });
        }
        if let Some(row) = row.as_ref().filter(|row| row.phase.terminal()) {
            let carrier = row
                .operation_id
                .as_ref()
                .and_then(|id| {
                    operations
                        .iter()
                        .position(|op| op.operation.id == *id && op.operation.status.terminal())
                })
                .or_else(|| {
                    row.attempt_id.as_ref().and_then(|id| {
                        operations
                            .iter()
                            .position(|op| op.operation.id == *id && op.operation.status.terminal())
                    })
                });
            let carrier = if let Some(index) = carrier {
                index
            } else {
                let id = format!(
                    "daily-record-{}",
                    planner_core::config::revision(row.id.as_bytes())
                );
                operations.push(fresh_operation(
                    row.finished_at.or(row.created_at).unwrap_or(0),
                    id,
                    "daily.record",
                    Some(row.profile.clone()),
                    format!("daily-record:{}", row.id),
                    &row.revision,
                    json!({"occurrence_id":row.id}),
                    if matches!(row.phase, Phase::Succeeded | Phase::Skipped) {
                        Status::Succeeded
                    } else {
                        Status::Failed
                    },
                    Some(row.view()),
                ));
                operations.len() - 1
            };
            let operation = &mut operations[carrier].operation;
            let result = operation.result.get_or_insert_with(|| json!({}));
            result["daily_archive"] = json!(row);
            let index = json!({"operation_id":operation.id});
            changes.push(change(store, "daily.history", &row.id, index.clone())?);
            changes.push(change(store, "daily.gc", &row.id, index)?);
        }
        if fact.expected.is_none() {
            admitted.extend(row);
        }
    }
    changes.extend(compose::bind_admitted(store, &admitted, facts)?);
    Store::commit_control(store, &changes, &operations, events)?;
    compact(store)?;
    Ok(())
}
/// Remove bulky current facts once the terminal operation contains their durable copy.
pub fn compact(store: &mut Store) -> Result<()> {
    for (id, index) in store.facts("daily.gc")? {
        let operation = index.value["operation_id"]
            .as_str()
            .ok_or("daily GC pointer invalid")?;
        let archived = store.get(operation)?.ok_or("daily GC carrier missing")?;
        if !archived.status.terminal()
            || archived
                .result
                .as_ref()
                .is_none_or(|result| result["daily_archive"]["id"] != id)
        {
            return Err("daily GC carrier invalid".into());
        }
        let mut removals = vec![FactChange {
            namespace: "daily.gc".into(),
            key: id.clone(),
            expected: Some(index.version),
            value: None,
        }];
        if let Some(row) = store.fact(OCC, &id)? {
            removals.push(FactChange {
                namespace: OCC.into(),
                key: id,
                expected: Some(row.version),
                value: None,
            });
        }
        Store::commit_control(store, &removals, &[], &[])?;
    }
    Ok(())
}
pub(super) fn change(
    store: &Store,
    namespace: &str,
    key: &str,
    value: Value,
) -> Result<FactChange> {
    Ok(FactChange {
        namespace: namespace.into(),
        key: key.into(),
        expected: store.fact(namespace, key)?.map(|f| f.version),
        value: Some(value),
    })
}
pub(super) fn occurrence_change(store: &Store, row: &Occurrence) -> Result<FactChange> {
    change(store, OCC, &row.id, json!(row))
}
pub(super) fn op_change(
    store: &Store,
    now: i64,
    id: &str,
    status: Status,
    result: Option<Value>,
    error: Option<String>,
) -> Result<OperationChange> {
    let mut operation = store.get(id)?.ok_or("operation missing")?;
    let expected = operation.status;
    operation.status = status;
    operation.result = result;
    operation.error = error;
    Ok(OperationChange {
        operation,
        expected: Some(expected),
        at: now,
    })
}
#[allow(clippy::too_many_arguments)]
pub(super) fn fresh_operation(
    now: i64,
    id: String,
    action: &str,
    profile: Option<String>,
    key: String,
    revision: &str,
    params: Value,
    status: Status,
    result: Option<Value>,
) -> OperationChange {
    OperationChange {
        operation: Operation {
            id,
            request: Request {
                action: action.into(),
                profile,
                idempotency_key: key,
                config_revision: revision.into(),
                params,
                latest_start_at: None,
            },
            status,
            cancel_requested: false,
            result,
            error: None,
        },
        expected: None,
        at: now,
    }
}
pub(super) fn duplicate(
    store: &Store,
    method: &str,
    params: &Value,
) -> std::result::Result<Option<Value>, ApiError> {
    let key = params
        .get("idempotency_key")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 200)
        .ok_or_else(|| api(Code::InvalidRequest, "nonempty idempotency_key required"))?;
    if let Some(old) = store.find(key)? {
        if old.request.action != method || old.request.params != *params {
            return Err(api(Code::Conflict, "idempotency parameters changed"));
        }
        if matches!(method, "daily.run" | "schedule.run") && !params["after"].is_null() {
            return compose::followup_ack(store, &old).map(Some);
        }
        return Ok(Some(json!({"operation_id":old.id,"accepted":true})));
    }
    Ok(None)
}
pub fn paused(store: &Store, profile: &str) -> Result<bool> {
    Ok(store
        .fact("daily.pause", profile)?
        .is_some_and(|f| f.value["paused"] == true))
}
pub(crate) fn ack_if_known(
    store: &Store,
    method: &str,
    params: &Value,
) -> std::result::Result<Option<Value>, ApiError> {
    duplicate(store, method, params)
}
