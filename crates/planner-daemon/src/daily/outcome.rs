//! Settle worker results and determine which work is eligible for retry.
use super::cancellation::{stop_requested, yielded_reason};
use super::definition::ordered_ids;
use super::model::{
    Business, BusinessReport, BusinessState, DailyFailure, DailyRound, FailureKind, Occurrence,
    Phase,
};
use super::production::{applied_changes, intent};
use super::storage::{change, commit, get, occurrence_change, op_change};
use super::{MAINTENANCE_EXEMPTION, audit};
use crate::Result;
use planner_core::state::{Status, Store};
use planner_runtime::core::{CoreCapabilities, RunReport};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

const MAX_STORED_EVIDENCE: usize = 8;

fn compact_evidence(evidence: &mut Vec<String>) {
    if evidence.len() <= MAX_STORED_EVIDENCE {
        return;
    }
    let omitted = evidence.len() - 7;
    let tail: Vec<String> = evidence.drain(evidence.len() - 5..).collect();
    evidence.truncate(2);
    evidence.push(format!("...({omitted} omitted)"));
    evidence.extend(tail);
}

fn compact_outcome_for_archive(
    outcome: Option<&planner_execution::ExecutionOutcome>,
) -> Option<serde_json::Value> {
    let outcome = outcome?;
    let mut value = serde_json::to_value(outcome).ok()?;
    if let Some(businesses) = value
        .get_mut("businesses")
        .and_then(serde_json::Value::as_array_mut)
    {
        for business in businesses {
            if let Some(ev) = business
                .get_mut("evidence")
                .and_then(serde_json::Value::as_array_mut)
                && ev.len() > MAX_STORED_EVIDENCE
            {
                let omitted = ev.len() - 7;
                let tail: Vec<serde_json::Value> = ev.drain(ev.len() - 5..).collect();
                ev.truncate(2);
                ev.push(json!({"omitted": omitted}));
                ev.extend(tail);
            }
        }
    }
    Some(value)
}

fn normalized_business(row: &Occurrence, report: &BusinessReport) -> Result<Vec<Business>> {
    let expected: BTreeSet<_> = row
        .attempts
        .last()
        .map(|attempt| &attempt.task_ids)
        .unwrap_or(&row.selected_ids)
        .iter()
        .cloned()
        .collect();
    let mut latest = BTreeMap::new();
    for business in &report.tasks {
        let mut compacted = business.clone();
        compact_evidence(&mut compacted.evidence);
        if !expected.contains(&business.id)
            || latest.insert(business.id.clone(), compacted).is_some()
        {
            return Err("daily backend reported unknown or duplicate task ID".into());
        }
        if matches!(
            business.status,
            BusinessState::Completed | BusinessState::Failed
        ) && business.evidence.is_empty()
            && !(business.status == BusinessState::Failed
                && row.business_manifest.iter().any(|entry| {
                    entry.id == business.id
                        && matches!(
                            entry.state,
                            planner_planning::daily::PreparedState::Failed { .. }
                        )
                }))
        {
            return Err("business completion/failure lacks evidence".into());
        }
    }
    let mut merged: BTreeMap<_, _> = row
        .business
        .iter()
        .map(|b| (b.id.clone(), b.clone()))
        .collect();
    for id in &row.selected_ids {
        if row.yielded_to_schedule.is_some()
            && latest.get(id).is_none_or(|business| {
                !matches!(
                    business.status,
                    BusinessState::Completed | BusinessState::Skipped
                )
            })
            && merged.get(id).is_some_and(|business| {
                matches!(
                    business.status,
                    BusinessState::Completed | BusinessState::Skipped
                )
            })
        {
            continue;
        }
        merged.insert(
            id.clone(),
            latest.remove(id).unwrap_or(Business {
                id: id.clone(),
                status: BusinessState::Pending,
                evidence: Vec::new(),
                retryable: false,
                reason: Some("backend returned no terminal evidence for selected business".into()),
            }),
        );
    }
    let order = if row.business_manifest.is_empty() {
        ordered_ids(&row.definition.schedule)
    } else {
        row.business_manifest
            .iter()
            .filter(|entry| entry.selectable())
            .map(|entry| entry.id.clone())
            .collect()
    };
    Ok(order
        .into_iter()
        .filter_map(|id| merged.remove(&id))
        .collect())
}
/// Terminal business evidence and retry/control facts commit with the actual attempt result.
pub fn finished(
    store: &mut Store,
    id: &str,
    attempt_id: &str,
    report: &BusinessReport,
    transport: Option<&RunReport>,
    now: i64,
) -> Result<Phase> {
    finish(store, id, attempt_id, report, transport, now, false)
}

/// The actor has observed the executor's process exit. Missing business evidence
/// must not retain ownership of an emulator that is no longer being operated.
pub fn finished_after_exit(
    store: &mut Store,
    id: &str,
    attempt_id: &str,
    report: &BusinessReport,
    transport: Option<&RunReport>,
    now: i64,
) -> Result<Phase> {
    finish(store, id, attempt_id, report, transport, now, true)
}

fn finish(
    store: &mut Store,
    id: &str,
    attempt_id: &str,
    report: &BusinessReport,
    transport: Option<&RunReport>,
    now: i64,
    executor_exited: bool,
) -> Result<Phase> {
    let mut row = get(store, id)?.ok_or("daily occurrence missing")?;
    if row.attempt_id.as_deref() == Some(attempt_id)
        && !matches!(row.phase, Phase::Preparing | Phase::Running)
    {
        if row
            .attempts
            .last()
            .and_then(|attempt| attempt.report_digest.as_deref())
            != Some(planner_core::config::revision(&serde_json::to_vec(report)?).as_str())
        {
            return Err("daily attempt already has different business evidence".into());
        }
        return Ok(row.phase);
    }
    if row.attempt_id.as_deref() != Some(attempt_id)
        || !matches!(row.phase, Phase::Preparing | Phase::Running)
    {
        return Err("daily attempt no longer owns occurrence".into());
    }
    let mut facts = if let Some(outcome) = &report.outcome {
        crate::ledger::changes(store, &row.profile, attempt_id, outcome, now)?
    } else {
        Vec::new()
    };
    row.business = normalized_business(&row, report)?;
    if let Some(outcome) = &report.outcome {
        use planner_execution::LedgerEvent;
        // Keep verified wins across retries while Skland catches up.
        for event in &outcome.ledger {
            let (activity, stage, raid) = match event {
                LedgerEvent::StageCleared {
                    activity_id,
                    stage_id,
                    is_raid,
                    ..
                } => (activity_id, stage_id, *is_raid),
                LedgerEvent::StoryViewed {
                    activity_id,
                    stage_id,
                    ..
                } => (activity_id, stage_id, false),
                _ => continue,
            };
            row.cleared_this_run
                .entry(activity.clone())
                .or_default()
                .insert((stage.clone(), raid));
        }
        for b in &outcome.businesses {
            if let Some(value) = b.details.get("pending_commerce") {
                row.commerce_resume
                    .insert(b.id.clone(), serde_json::from_value(value.clone())?);
            } else if matches!(
                b.status,
                planner_execution::BusinessStatus::Succeeded
                    | planner_execution::BusinessStatus::Skipped
            ) {
                row.commerce_resume.remove(&b.id);
            }
            if let Some(activity) = b.details["clearance_activity"].as_str()
                && let Some(completed) = b.details.pointer("/clearance/completed")
            {
                row.cleared_this_run
                    .entry(activity.into())
                    .or_default()
                    .extend(serde_json::from_value::<
                        BTreeSet<planner_planning::catalog::StageKey>,
                    >(completed.clone())?);
            }
        }
    }
    audit::reconcile_report(&mut row, report, attempt_id, now);
    facts.extend(audit::generation_change(store, &row)?);
    let yielded = report
        .outcome
        .as_ref()
        .is_some_and(|outcome| outcome.status == planner_execution::ExecutionStatus::Yielded);
    if let Some(outcome) = &report.outcome {
        let mut diagnostics: Vec<_> = outcome
            .businesses
            .iter()
            .filter(|result| result.infrast_plan_rejected())
            .map(|result| planner_planning::daily::PreparationDiagnostic {
                kind: "infrast_plan".into(),
                reason: result.reason.clone(),
                owners: vec![result.id.clone()],
            })
            .collect();
        diagnostics.extend(outcome.businesses.iter().filter_map(|result| {
            let code = result
                .details
                .pointer("/dynamic/clearance/missing_raid_copilot")?
                .as_str()?;
            Some(planner_planning::daily::PreparationDiagnostic {
                kind: "copilot:raid_missing".into(),
                reason: format!("{code} 突袭尚未通关，当前没有覆盖该难度的可用作业。"),
                owners: vec![result.id.clone()],
            })
        }));
        if !diagnostics.is_empty() {
            if let Some(mut current) = store
                .fact("daily.issues", &row.profile)?
                .map(|fact| fact.value)
                && current["occurrence_id"] == row.id
                && let Some(issues) = current["issues"].as_array_mut()
            {
                for diagnostic in &diagnostics {
                    issues.push(serde_json::to_value(diagnostic)?);
                }
                facts.push(change(store, "daily.issues", &row.profile, current)?);
            }
            row.diagnostics.extend(diagnostics);
        }
    }
    let disconnected = !report.recovery_required
        && report.outcome.as_ref().is_some_and(|outcome| {
            outcome.attempt_id == attempt_id
                && outcome.status == planner_execution::ExecutionStatus::Disconnected
        })
        && transport.is_some_and(|report| report.attempt_id == attempt_id);
    let previous_base = if row.round == DailyRound::Remaining {
        row.infrast_ids()
    } else {
        BTreeSet::new()
    };
    let base_failed = row
        .business
        .iter()
        .any(|b| previous_base.contains(&b.id) && b.status == BusinessState::Failed);
    let uncertain =
        report.recovery_required
            || row.business_manifest.iter().any(|entry| {
                entry.scope == planner_planning::daily::BusinessScope::Attempt
                    && !report.tasks.iter().any(|business| business.id == entry.id)
            })
            || !disconnected
                && report
                    .tasks
                    .iter()
                    .chain(row.business.iter().filter(|b| {
                        row.repair_resume.is_none() || row.selected_ids.contains(&b.id)
                    }))
                    .any(|business| business.status == BusinessState::Unknown);
    let cancelled = row.yielded_to_schedule.is_some()
        || report.cancelled
        || stop_requested(store, Some(attempt_id))?;
    if row.yielded_to_schedule.is_some() {
        row.phase = Phase::Cancelled;
        row.reason = yielded_reason(&row);
    } else if uncertain && !executor_exited {
        row.phase = Phase::RecoveryRequired;
        row.reason = Some("daily business outcome is unknown; never replayed".into());
    } else if cancelled {
        row.phase = Phase::Cancelled;
        row.reason = Some("explicit cancellation completed".into());
    } else {
        let errors: Vec<_> = row
            .business
            .iter()
            .chain(report.tasks.iter().filter(|business| {
                row.business_manifest.iter().any(|entry| {
                    entry.id == business.id
                        && entry.scope == planner_planning::daily::BusinessScope::Attempt
                })
            }))
            .filter(|b| {
                b.status == BusinessState::Failed
                    && !previous_base.contains(&b.id)
                    && (row.repair_resume.is_none() || row.selected_ids.contains(&b.id))
            })
            .collect();
        let pending: Vec<_> = row
            .business
            .iter()
            .filter(|b| {
                !previous_base.contains(&b.id)
                    && (row.repair_resume.is_none() || row.selected_ids.contains(&b.id))
                    && !matches!(b.status, BusinessState::Completed | BusinessState::Skipped)
                    && !(b.status == BusinessState::Failed
                        && b.reason
                            .as_deref()
                            .is_some_and(CoreCapabilities::is_requirement_failure))
            })
            .map(|b| b.id.clone())
            .collect();
        let lifecycle_pending = report.tasks.iter().any(|business| {
            row.business_manifest.iter().any(|entry| {
                entry.id == business.id
                    && entry.scope == planner_planning::daily::BusinessScope::Attempt
            }) && !matches!(
                business.status,
                BusinessState::Completed | BusinessState::Skipped
            )
        });
        if yielded && !uncertain && errors.is_empty() && !pending.is_empty() {
            row.phase = Phase::Pending;
            row.reason = Some("yielded for infrast repair".into());
            row.due_at = now;
            row.selected_ids = pending;
        } else if !uncertain
            && errors.is_empty()
            && pending.is_empty()
            && (!lifecycle_pending || yielded)
        {
            row.phase = if row
                .business
                .iter()
                .filter(|b| !previous_base.contains(&b.id))
                .all(|business| business.status == BusinessState::Skipped)
            {
                Phase::Skipped
            } else {
                Phase::Succeeded
            };
            row.reason = None;
        } else {
            let retryable = (disconnected || executor_exited && uncertain) && !pending.is_empty()
                || errors.iter().any(|b| b.retryable);
            let number = row.retry_number + 1;
            let delay = [300, 600, 900].get(row.retry_number as usize).copied();
            let due = delay.and_then(|d| now.checked_add(if row.queue.is_some() { 0 } else { d }));
            if retryable
                && row.repair_resume.is_none()
                && number <= 3
                && due.is_some_and(|due| due < row.expires_at)
            {
                row.phase = Phase::RetryWaiting;
                row.retry_number = number;
                row.due_at = due.unwrap();
                row.selected_ids = pending;
                row.reason = Some(
                    if disconnected {
                        "Core disconnected; unfinished business will be replanned"
                    } else {
                        "explicit failed business will be replanned from fresh observations"
                    }
                    .into(),
                );
            } else {
                row.phase = Phase::Failed;
                row.reason = Some("business failed or recovery window exhausted".into());
            }
        }
    }
    let mut production_uncertain = false;
    if let Some(applied) = &report.orundum {
        facts.extend(applied_changes(store, &row.profile, attempt_id, applied)?);
    } else if let Some(mut value) = intent(store, &row.profile)?
        && value.attempt_id.as_deref() == Some(attempt_id)
        && value.status == "applying"
    {
        if disconnected
            && row.phase == Phase::RetryWaiting
            && value
                .business_id
                .as_ref()
                .is_some_and(|id| row.selected_ids.contains(id))
        {
            value.status = "pending".into();
            value.attempt_id = None;
            value.business_id = None;
        } else {
            production_uncertain = true;
            value.status = "uncertain".into();
            row.phase = if row.yielded_to_schedule.is_some() || cancelled && executor_exited {
                Phase::Cancelled
            } else if executor_exited {
                Phase::Failed
            } else {
                Phase::RecoveryRequired
            };
            row.reason = yielded_reason(&row)
                .or_else(|| Some("production intent has no confirmed application evidence".into()));
        }
        facts.push(change(store, "daily.intent", &row.profile, json!(value))?);
    }
    let completed_round = row.phase;
    let attempt_reason = row.reason.clone();
    if let DailyRound::Infrast { remaining } = &row.round
        && !remaining.is_empty()
        && (matches!(completed_round, Phase::Succeeded | Phase::Skipped)
            || completed_round == Phase::Failed
                && !uncertain
                && !cancelled
                && !row.business.is_empty()
                && row.business.iter().all(|b| {
                    matches!(
                        b.status,
                        BusinessState::Failed | BusinessState::Completed | BusinessState::Skipped
                    )
                })
                && !production_uncertain)
    {
        row.selected_ids = remaining.clone();
        row.round = DailyRound::Remaining;
        row.phase = Phase::Pending;
        row.retry_number = 0;
        row.activity_scope = None;
        row.reason = None;
        row.due_at = now;
    }
    if base_failed && matches!(completed_round, Phase::Succeeded | Phase::Skipped) {
        row.phase = Phase::Failed;
        row.reason = Some("remaining daily work finished after an unsuccessful base round".into());
    }
    audit::after_round(&mut row, now);
    let attempt_status = match completed_round {
        Phase::Pending if yielded => Status::Succeeded,
        Phase::RecoveryRequired => Status::RecoveryRequired,
        Phase::Cancelled => Status::Cancelled,
        Phase::Succeeded | Phase::Skipped => Status::Succeeded,
        _ => Status::Failed,
    };
    if row.phase.terminal() {
        row.finished_at = Some(now);
    }
    if let Some(receipt) = row.maintenance_exemption() {
        facts.push(change(store, MAINTENANCE_EXEMPTION, "latest", receipt)?);
    }
    if let Some(attempt) = row.attempts.last_mut() {
        attempt.finished_at = Some(now);
        attempt.status = completed_round;
        attempt.business_results = report
            .tasks
            .iter()
            .cloned()
            .map(|mut b| {
                compact_evidence(&mut b.evidence);
                b
            })
            .collect();
        attempt.reason = attempt_reason.clone();
        attempt.report_digest = Some(planner_core::config::revision(&serde_json::to_vec(report)?));
    }
    facts.push(occurrence_change(store, &row)?);
    let mut prepared = store.fact("execution", attempt_id)?.map(|fact| fact.value);
    if let Some(value) = prepared.as_mut() {
        planner_core::state::compact_prepared_value(value);
    }
    let compact_outcome = compact_outcome_for_archive(report.outcome.as_ref());
    let result = json!({"occurrence":row.view(),"business_verified":completed_round==Phase::Succeeded,"transport":transport,"business_results":row.business,"prepared":prepared,"execution_outcome_ref":report.outcome.as_ref().map(|_|attempt_id),"execution_outcome":compact_outcome});
    let mut operations = vec![op_change(
        store,
        now,
        attempt_id,
        attempt_status,
        Some(result),
        attempt_reason,
    )?];
    if let Some(id) = &row.operation_id {
        let status = match row.phase {
            Phase::Pending | Phase::RetryWaiting | Phase::AwaitingAudit => Status::Queued,
            Phase::Succeeded | Phase::Skipped => Status::Succeeded,
            Phase::Cancelled => Status::Cancelled,
            Phase::RecoveryRequired => Status::RecoveryRequired,
            _ => Status::Failed,
        };
        operations.push(op_change(
            store,
            now,
            id,
            status,
            Some(row.view()),
            row.reason.clone(),
        )?);
    }
    let mut events = vec![("daily", row.view())];
    if row.phase == Phase::Failed {
        events.push((
            "alert",
            json!({
                "kind":"daily_failed", "profile":row.profile,
                "occurrence_id":row.id, "attempt_id":attempt_id,
                "retry_number":row.retry_number, "reason":row.reason, "at":now,
            }),
        ));
    }
    commit(store, &facts, &operations, &events)?;
    crate::logging::daily_round(store, &row, report, completed_round);
    Ok(row.phase)
}
pub fn preparation_failed(
    store: &mut Store,
    id: &str,
    attempt_id: &str,
    failure: &DailyFailure,
    now: i64,
) -> Result<Phase> {
    let mut row = get(store, id)?.ok_or("daily occurrence missing")?;
    if row.yielded_to_schedule.is_none()
        && matches!(failure.kind, FailureKind::NotRunning | FailureKind::Expired)
    {
        row.phase = if failure.kind == FailureKind::NotRunning {
            Phase::NotRunning
        } else {
            Phase::Expired
        };
        row.finished_at = Some(now);
        if let Some(attempt) = row.attempts.last_mut() {
            attempt.finished_at = Some(now);
            attempt.status = row.phase;
            attempt.reason = Some(failure.to_string());
        }
        row.reason = Some(
            if failure.kind == FailureKind::NotRunning {
                "模拟器未运行。请手动打开，或重启 daemon 以启动已绑定的实例。"
            } else {
                "daily execution window expired before admission"
            }
            .into(),
        );
        let mut operations = vec![op_change(
            store,
            now,
            attempt_id,
            Status::Failed,
            Some(row.view()),
            row.reason.clone(),
        )?];
        if let Some(id) = &row.operation_id {
            operations.push(op_change(
                store,
                now,
                id,
                Status::Failed,
                Some(row.view()),
                row.reason.clone(),
            )?);
        }
        let mut facts = vec![occurrence_change(store, &row)?];
        if failure.kind == FailureKind::NotRunning {
            facts.push(change(
                store,
                "daily.issues",
                &row.profile,
                json!({
                    "occurrence_id":row.id,
                    "issues":[{"kind":"emulator_not_running","reason":row.reason,"owners":[row.profile]}],
                }),
            )?);
        }
        commit(store, &facts, &operations, &[("daily", row.view())])?;
        return Ok(row.phase);
    }
    let retry_preparation =
        (row.retry_number > 0 || row.queue.is_some()) && failure.kind == FailureKind::Preparation;
    let tasks = row
        .selected_ids
        .iter()
        .map(|id| Business {
            id: id.clone(),
            status: if retry_preparation {
                BusinessState::Failed
            } else {
                BusinessState::Pending
            },
            evidence: if retry_preparation {
                vec!["preparation:explicit_failure".into()]
            } else {
                vec![]
            },
            retryable: retry_preparation,
            reason: Some(failure.to_string()),
        })
        .collect();
    finished(
        store,
        id,
        attempt_id,
        &BusinessReport {
            tasks,
            cancelled: failure.kind == FailureKind::Cancelled,
            recovery_required: failure.kind == FailureKind::RecoveryRequired,
            orundum: None,
            outcome: None,
        },
        None,
        now,
    )
}
