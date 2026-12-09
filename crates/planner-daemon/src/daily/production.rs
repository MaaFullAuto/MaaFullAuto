//! Manage production strategy intents and apply dated evidence.
use super::model::{AppliedProduction, Intent, Phase};
use super::storage::{active_rows, change, commit};
use crate::Result;
use planner_core::config::Strategy;
use planner_core::state::{FactChange, Store};
use serde_json::json;
use std::collections::BTreeSet;

pub fn intent(store: &Store, profile: &str) -> Result<Option<Intent>> {
    store
        .fact("daily.intent", profile)?
        .map(|f| Ok(serde_json::from_value(f.value)?))
        .transpose()
}
pub fn start_intent(
    store: &mut Store,
    profile: &str,
    attempt: &str,
    intent_id: &str,
    business_id: &str,
) -> Result<bool> {
    let Some(mut value) = intent(store, profile)? else {
        return Ok(false);
    };
    if value.intent_id != intent_id || value.status != "pending" {
        return Ok(false);
    }
    let occurrence = active_rows(store)?
        .into_iter()
        .find(|r| {
            r.profile == profile
                && r.attempt_id.as_deref() == Some(attempt)
                && r.phase == Phase::Running
        })
        .ok_or("intent has no running daily attempt")?;
    let valid = occurrence.selected_ids.iter().any(|id| id == business_id)
        && business_id
            .strip_prefix("task:")
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|index| occurrence.definition.schedule.tasks.get(index))
            .is_some_and(|t| {
                t.task_type == "Infrast"
                    && t.strategy == Strategy::Expert
                    && t.files.contains_key("orundum")
            });
    if !valid {
        return Ok(false);
    }
    value.status = "applying".into();
    value.attempt_id = Some(attempt.into());
    value.business_id = Some(business_id.into());
    commit(
        store,
        &[change(store, "daily.intent", profile, json!(value))?],
        &[],
        &[],
    )?;
    Ok(true)
}
pub(super) fn applied_changes(
    store: &Store,
    profile: &str,
    attempt: &str,
    report: &AppliedProduction,
) -> Result<Vec<FactChange>> {
    if let Some(history) = store.fact("daily.intent.history", &report.intent_id)? {
        let value: Intent = serde_json::from_value(history.value)?;
        if value.profile == profile
            && value.attempt_id.as_deref() == Some(attempt)
            && report.attempt_id == attempt
            && value.business_id.as_deref() == Some(report.business_id.as_str())
            && value.applied_at == Some(report.applied_at)
            && value.evidence == report.evidence
            && report.mode == "orundum"
        {
            return Ok(Vec::new());
        }
        return Err("production evidence conflicts with applied intent".into());
    }
    let value = intent(store, profile)?.ok_or("production intent missing")?;
    if value.status != "applying"
        || value.intent_id != report.intent_id
        || value.attempt_id.as_deref() != Some(attempt)
        || report.attempt_id != attempt
        || value.business_id.as_deref() != Some(report.business_id.as_str())
        || report.mode != "orundum"
        || report.evidence.len() != 6
        || report.evidence.iter().any(|s| s.is_empty())
        || report.evidence.iter().collect::<BTreeSet<_>>().len() != 6
    {
        return Err("production report does not match applying intent or actual evidence".into());
    }
    let fence = store
        .fact("daily.observation", profile)?
        .and_then(|f| f.value["applied_at"].as_i64())
        .unwrap_or(i64::MIN)
        .max(report.applied_at);
    let mut complete = value;
    complete.status = "applied".into();
    complete.applied_at = Some(report.applied_at);
    complete.evidence = report.evidence.clone();
    Ok(vec![
        change(
            store,
            "daily.intent.history",
            &complete.intent_id,
            json!(complete),
        )?,
        FactChange {
            namespace: "daily.intent".into(),
            key: profile.into(),
            expected: store.fact("daily.intent", profile)?.map(|f| f.version),
            value: None,
        },
        change(
            store,
            "daily.observation",
            profile,
            json!({"applied_at":fence}),
        )?,
    ])
}
/// Call during fresh account preparation, never from a query. A stale non-orundum observation cannot switch back.
pub fn validate_observation(
    store: &Store,
    profile: &str,
    store_ts: i64,
    mode: &str,
    manual_entry: Option<&str>,
) -> Result<()> {
    if let Some(fence) = store
        .fact("daily.observation", profile)?
        .and_then(|f| f.value["applied_at"].as_i64())
        && store_ts < fence
        && mode != "orundum"
        && manual_entry.is_none()
    {
        return Err("Skland observation predates confirmed production application; refusing stale switch-back".into());
    }
    Ok(())
}
#[derive(Debug, Clone)]
pub enum Signal {
    IntentStart {
        query_id: String,
        intent_id: String,
        business_id: String,
    },
    ProductionApplied(AppliedProduction),
}
pub fn production_applied(
    store: &mut Store,
    profile: &str,
    attempt: &str,
    report: &AppliedProduction,
) -> Result<()> {
    let changes = applied_changes(store, profile, attempt, report)?;
    commit(
        store,
        &changes,
        &[],
        &[(
            "orundum_applied",
            json!({"profile":profile,"intent_id":report.intent_id,"attempt_id":attempt,"applied_at":report.applied_at}),
        )],
    )?;
    Ok(())
}
pub fn check_observation_after(
    applied_after: Option<i64>,
    store_ts: i64,
    mode: &str,
    manual_entry: Option<&str>,
) -> Result<()> {
    if applied_after.is_some_and(|fence| store_ts < fence)
        && mode != "orundum"
        && manual_entry.is_none()
    {
        return Err(
            "Skland snapshot predates confirmed production; stale switch-back refused".into(),
        );
    }
    Ok(())
}
