//! Prepare attempts and commit worker admission.
use super::audit;
use super::cancellation::stop_requested;
use super::definition::freeze;
use super::model::{Attempt, DailyRequest, DailyRound, Occurrence, Phase, Source};
use super::production::intent;
use super::storage::{change, commit, fresh_operation, get, occurrence_change, op_change};
use super::timetable::applicable;
use crate::Result;
use crate::runtime::Binding;
use planner_core::config::Snapshot;
use planner_core::state::{FactChange, Status, Store};
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;

pub fn begin(
    store: &mut Store,
    row: &Occurrence,
    attempt_id: &str,
    binding: &Binding,
    root: &Path,
    now: i64,
) -> Result<DailyRequest> {
    let mut row = get(store, &row.id)?.ok_or("daily occurrence disappeared")?;
    if !matches!(row.phase, Phase::Pending | Phase::RetryWaiting)
        || now < row.due_at
        || now >= row.expires_at
    {
        return Err("daily dispatch is no longer eligible".into());
    }
    let missing_frozen =
        row.definition.frozen && row.definition.files.iter().any(|file| !file.path.is_file());
    if row.source == Source::Periodic
        && ((row.queue.is_none() && row.retry_number > 0) || missing_frozen)
    {
        row.definition.frozen = false;
        row.definition.files.clear();
    }
    freeze(&mut row.definition, &root.join("daily-files"))?;
    row.selected_ids = applicable(&row, now)?;
    if row.queue.as_ref().is_some_and(|q| q.rounds == 2) && row.attempts.is_empty() {
        let base = row.infrast_ids();
        let (infrast, remaining): (Vec<_>, Vec<_>) = row
            .selected_ids
            .iter()
            .cloned()
            .partition(|id| base.contains(id));
        if infrast.is_empty() {
            row.round = DailyRound::Remaining;
        } else {
            row.round = DailyRound::Infrast { remaining };
            row.selected_ids = infrast;
        }
    }
    row.phase = Phase::Preparing;
    row.attempt_id = Some(attempt_id.into());
    row.attempts.push(Attempt {
        id: attempt_id.into(),
        number: row.retry_number,
        round: row.shared().then(|| row.round.name().to_owned()),
        created_at: now,
        started_at: None,
        finished_at: None,
        status: Phase::Preparing,
        task_ids: row.selected_ids.clone(),
        business_results: Vec::new(),
        reason: None,
        report_digest: None,
    });
    let attempt = fresh_operation(
        now,
        attempt_id.into(),
        "daily.attempt",
        Some(row.profile.clone()),
        format!("daily-attempt:{}:{}", row.id, row.attempts.len() - 1),
        &row.revision,
        json!({"occurrence_id":row.id,"retry_number":row.retry_number,"task_ids":row.selected_ids}),
        Status::Preparing,
        None,
    );
    let mut operations = vec![attempt];
    if let Some(id) = &row.operation_id {
        operations.push(op_change(
            store,
            now,
            id,
            Status::Preparing,
            Some(row.view()),
            None,
        )?);
    }
    let current_intent = intent(store, &row.profile)?
        .filter(|i| i.status == "pending")
        .map(|i| i.intent_id);
    let observation_after = store
        .fact("daily.observation", &row.profile)?
        .and_then(|f| f.value["applied_at"].as_i64());
    let facts = crate::ledger::preparation_facts(store, &row.profile)?;
    commit(
        store,
        &[
            occurrence_change(store, &row)?,
            change(store, "execution", attempt_id, json!(binding))?,
        ],
        &operations,
        &[],
    )?;
    // Preserve the full schedule on disk and original task indices in both rounds.
    // A fresh Fight round can thus discover its own activity rewards as usual.
    if row.round != DailyRound::Full {
        for (index, task) in row.definition.schedule.tasks.iter_mut().enumerate() {
            let in_round =
                matches!(row.round, DailyRound::Infrast { .. }) == (task.task_type == "Infrast");
            task.enabled &= in_round
                && (row.activity_scope.is_some()
                    || row.selected_ids.contains(&format!("task:{index}")));
        }
        let paths = row.definition.input_paths();
        row.definition
            .files
            .retain(|file| paths.contains(&file.original));
    }
    Ok(DailyRequest {
        occurrence: row,
        attempt_id: attempt_id.into(),
        manual_entry: current_intent,
        observation_after,
        facts,
    })
}
pub fn dispatched(
    store: &mut Store,
    id: &str,
    attempt_id: &str,
    now: i64,
    snapshot: Option<&Snapshot>,
) -> Result<bool> {
    let mut row = get(store, id)?.ok_or("occurrence missing")?;
    let cancelled = row
        .operation_id
        .as_ref()
        .map(|id| store.get(id))
        .transpose()?
        .flatten()
        .is_some_and(|op| op.cancel_requested);
    let allowed = row.phase == Phase::Preparing
        && row.attempt_id.as_deref() == Some(attempt_id)
        && row.due_at <= now
        && now < row.expires_at
        && !cancelled
        && !stop_requested(store, Some(attempt_id))?
        && snapshot.map_or(
            !row.shared() && row.definition.schedule.timetable.is_none(),
            |s| row.shared_binding_current(s),
        )
        && (row.queue.is_some()
            || row.admitted_timetable()
            || row.source != Source::Periodic
            || snapshot.is_some_and(|s| s.revision == row.revision));
    if allowed {
        row.phase = Phase::Running;
        row.started_at.get_or_insert(now);
        if let Some(attempt) = row.attempts.last_mut() {
            attempt.started_at = Some(now);
            attempt.status = Phase::Running;
        }
        let mut operations = vec![op_change(
            store,
            now,
            attempt_id,
            Status::Running,
            None,
            None,
        )?];
        if let Some(id) = &row.operation_id {
            operations.push(op_change(
                store,
                now,
                id,
                Status::Running,
                Some(row.view()),
                None,
            )?);
        }
        commit(store, &[occurrence_change(store, &row)?], &operations, &[])?;
    }
    Ok(allowed)
}

/// Accept only the frozen planner manifest. No business identifiers are inferred
/// from strings; automatic rewards are occurrence businesses in their own right.
pub fn prepared(
    store: &mut Store,
    id: &str,
    attempt_id: &str,
    binding: &Binding,
    complete_manifest: bool,
    now: i64,
) -> Result<()> {
    use planner_planning::daily::{BusinessKind, BusinessScope};
    let mut row = get(store, id)?.ok_or("daily occurrence missing")?;
    if row.phase != Phase::Preparing || row.attempt_id.as_deref() != Some(attempt_id) {
        return Err("prepared attempt lost occurrence ownership".into());
    }
    if binding.profile != row.profile {
        return Err("prepared profile mismatch".into());
    }
    let mut seen = BTreeSet::new();
    for entry in &binding.business_manifest {
        if entry.id.is_empty() || !seen.insert(entry.id.clone()) {
            return Err("invalid or duplicate manifest identity".into());
        }
        match &entry.kind {
            BusinessKind::Configured {
                task_index,
                task_type,
            } => {
                let task = row
                    .definition
                    .schedule
                    .tasks
                    .get(*task_index)
                    .ok_or("manifest task index outside frozen definition")?;
                if entry.scope != BusinessScope::Occurrence
                    || &task.task_type != task_type
                    || row.configured_ids.get(*task_index) != Some(&entry.id)
                {
                    return Err(
                        "manifest configured business differs from frozen definition".into(),
                    );
                }
            }
            BusinessKind::Reward {
                activity_id,
                fight_task_index,
            } if entry.scope == BusinessScope::Occurrence
                && !activity_id.is_empty()
                && fight_task_index.is_none_or(|index| {
                    row.definition
                        .schedule
                        .tasks
                        .get(index)
                        .is_some_and(|task| task.ordinary_fight())
                }) => {}
            BusinessKind::Lifecycle { .. } if entry.scope == BusinessScope::Attempt => {}
            _ => return Err("manifest business kind/scope mismatch".into()),
        }
        if row.activity_scope.is_some()
            && entry.selectable()
            && !row.selected_ids.contains(&entry.id)
        {
            return Err("retry introduced an unselected business".into());
        }
    }
    if let Some(scope) = &row.activity_scope
        && scope != &binding.activity_scope
    {
        return Err("prepared activity scope changed after admission".into());
    }
    // Empty manifests remain supported for static injected test backends. Native
    // preparation always supplies an executor request or a typed initial report.
    if complete_manifest {
        row.selected_ids = binding
            .business_manifest
            .iter()
            .filter(|entry| entry.selectable())
            .map(|entry| entry.id.clone())
            .collect();
        let mut merged = row
            .business_manifest
            .iter()
            .filter(|entry| entry.scope == BusinessScope::Occurrence)
            .cloned()
            .collect::<Vec<_>>();
        for entry in &binding.business_manifest {
            if let Some(old) = merged.iter_mut().find(|old| old.id == entry.id) {
                *old = entry.clone();
            } else {
                merged.push(entry.clone());
            }
        }
        row.business_manifest = merged;
        if let Some(attempt) = row.attempts.last_mut() {
            attempt.task_ids = binding
                .business_manifest
                .iter()
                .map(|entry| entry.id.clone())
                .collect();
        }
    }
    row.prepared_rosters.clear();
    if let Some(request) = &binding.executor_request {
        let plan = &request.prepared.admitted.plan;
        for task in &plan.tasks {
            if let Some(expected) = audit::Roster::from_plan(plan, &task.business_id) {
                row.prepared_rosters
                    .insert(task.business_id.clone(), expected);
            }
        }
    }
    row.activity_scope = Some(binding.activity_scope.clone());
    let base_ids = row.infrast_ids();
    row.diagnostics.retain(|diag| {
        row.round == DailyRound::Remaining
            && diag.owners.iter().any(|owner| base_ids.contains(owner))
    });
    row.diagnostics.extend(binding.diagnostics.iter().cloned());
    let mut issues = row.diagnostics.iter().map(|diagnostic| json!({"kind":diagnostic.kind,"reason":diagnostic.reason,"owners":diagnostic.owners})).collect::<Vec<_>>();
    for entry in &binding.business_manifest {
        if let planner_planning::daily::PreparedState::Failed { reason } = &entry.state {
            issues.push(
                json!({"kind":"business_preparation_failed","reason":reason,"owners":[entry.id]}),
            );
        }
    }
    let mut facts = vec![
        occurrence_change(store, &row)?,
        change(store, "execution", attempt_id, json!(binding))?,
        change(
            store,
            "daily.issues",
            &row.profile,
            json!({"occurrence_id":row.id,"issues":issues}),
        )?,
    ];
    facts.extend(crate::activity_state::remember(
        store,
        &binding.activity_lifetimes,
        &binding.activity_scope,
    )?);
    // A rejected entry is a terminal response to that request, not a latent
    // instruction to start producing shards on a later day with replenished stock.
    if let Some(mut pending) = intent(store, &row.profile)?
        && pending.status == "pending"
        && let Some(reason) = binding.business_manifest.iter().find_map(|entry| {
            if let planner_planning::daily::PreparedState::Failed { reason } = &entry.state
                && reason.starts_with(&format!("orundum_entry_rejected:{}:", pending.intent_id))
            {
                Some(reason)
            } else {
                None
            }
        })
    {
        pending.status = "rejected".into();
        let mut value = json!(pending);
        value["reason"] = json!(reason);
        value["rejected_at"] = json!(now);
        facts.push(change(
            store,
            "daily.intent.history",
            &pending.intent_id,
            value,
        )?);
        facts.push(FactChange {
            namespace: "daily.intent".into(),
            key: row.profile.clone(),
            expected: store.fact("daily.intent", &row.profile)?.map(|f| f.version),
            value: None,
        });
    }
    commit(
        store,
        &facts,
        &[],
        &[(
            "daily",
            json!({"kind":"prepared","occurrence_id":id,"at":now,"diagnostics":row.diagnostics}),
        )],
    )?;
    Ok(())
}
