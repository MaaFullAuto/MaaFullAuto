//! Daily RPC queries and admission of explicit control requests.
use super::definition::{bound_profile, freeze, inline, ordered_ids};
use super::model::{BusinessState, DailyRound, Definition, Intent, Occurrence, Phase, Source};
use super::production::intent;
use super::storage::{
    active_rows, change, commit, duplicate, fresh_operation, get, occurrence_change, op_change,
    paused,
};
use super::timetable::candidates;
use super::{api, compose, fault};
use crate::protocol::{ApiError, Code, Reply};
use chrono::DateTime;
use planner_core::config::workspace::{Scheme, schedule_id};
use planner_core::config::{Snapshot, Strategy};
use planner_core::state::{Status, Store};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

pub(super) fn profile(snapshot: &Snapshot, name: &str) -> std::result::Result<(), ApiError> {
    if snapshot
        .config
        .profiles
        .iter()
        .any(|p| p.name == name && p.enabled)
    {
        Ok(())
    } else {
        Err(api(Code::InvalidRequest, "profile is missing or disabled"))
    }
}
pub fn query(
    store: &Store,
    snapshot: Option<&Snapshot>,
    method: &str,
    params: Value,
    now: i64,
) -> Reply {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Params {
        profile: String,
        occurrence_id: Option<String>,
    }
    let p: Params = crate::protocol::parse(params)?;
    match method {
        "daily.get" => {
            let id = p
                .occurrence_id
                .ok_or_else(|| api(Code::InvalidRequest, "occurrence_id required"))?;
            let row = get(store, &id)
                .map_err(|_| fault())?
                .filter(|r| r.profile == p.profile)
                .ok_or_else(|| api(Code::NotFound, "daily occurrence not found"))?;
            Ok(row.view())
        }
        "daily.status" => Ok(
            json!({"profile":p.profile,"paused":paused(store,&p.profile).map_err(|_|fault())?,"occurrences":active_rows(store).map_err(|_|fault())?.into_iter().filter(|r|r.profile==p.profile&&!r.phase.terminal()).map(|r|r.view()).collect::<Vec<_>>()}),
        ),
        "daily.next" => {
            let snapshot =
                snapshot.ok_or_else(|| api(Code::InvalidConfig, "valid configuration required"))?;
            profile(snapshot, &p.profile)?;
            let occs = candidates(store, snapshot, &p.profile, now).map_err(|_| fault())?;
            let upcoming =
                super::timetable::upcoming_for_profile(store, snapshot, &p.profile, now, &occs)
                    .map_err(|_| fault())?;
            Ok(json!({
                "revision": snapshot.revision,
                "occurrences": occs.iter().map(Occurrence::view).collect::<Vec<_>>(),
                "upcoming": upcoming,
            }))
        }
        _ => Err(api(Code::NotFound, "daily query unavailable")),
    }
}
#[allow(clippy::too_many_arguments)]
pub fn control(
    store: &mut Store,
    snapshot: &Snapshot,
    config_path: &Path,
    state_root: &Path,
    method: &str,
    params: Value,
    now: i64,
    draining: bool,
    backend_available: bool,
) -> Reply {
    if let Some(ack) = duplicate(store, method, &params)? {
        return Ok(ack);
    }
    if draining {
        return Err(api(Code::Unavailable, "daemon is draining"));
    }
    let profile_name = params
        .get("profile")
        .and_then(Value::as_str)
        .ok_or_else(|| api(Code::InvalidRequest, "profile required"))?
        .to_owned();
    profile(snapshot, &profile_name)?;
    let key = params["idempotency_key"].as_str().unwrap().to_owned();
    let id = crate::random_id();
    let mut facts = Vec::new();
    let mut operations = Vec::new();
    let result;
    let status;
    match method {
        "daily.pause" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                profile: String,
                idempotency_key: String,
                paused: bool,
            }
            let p: P = crate::protocol::parse(params.clone())?;
            let _ = (&p.profile, &p.idempotency_key);
            result = json!({"profile":profile_name,"paused":p.paused});
            facts.push(
                change(store, "daily.pause", &profile_name, result.clone()).map_err(|_| fault())?,
            );
            status = Status::Succeeded;
        }
        "daily.retry_now" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                profile: String,
                idempotency_key: String,
                occurrence_id: String,
                attempt_id: String,
            }
            let p: P = crate::protocol::parse(params.clone())?;
            let _ = p.idempotency_key;
            let mut row = get(store, &p.occurrence_id)
                .map_err(|_| fault())?
                .filter(|row| row.profile == p.profile)
                .ok_or_else(|| api(Code::NotFound, "daily occurrence not found"))?;
            if row.phase != Phase::RetryWaiting
                || row.attempt_id.as_ref() != Some(&p.attempt_id)
                || now >= row.expires_at
            {
                return Err(api(
                    Code::Conflict,
                    "retry is no longer waiting for this attempt",
                ));
            }
            row.due_at = now.min(row.due_at);
            row.state_version += 1;
            result = row.view();
            if let Some(parent) = &row.operation_id {
                operations.push(
                    op_change(
                        store,
                        now,
                        parent,
                        Status::Queued,
                        Some(result.clone()),
                        None,
                    )
                    .map_err(|_| fault())?,
                );
            }
            facts.push(occurrence_change(store, &row).map_err(|_| fault())?);
            status = Status::Succeeded;
        }
        "daily.skip" | "daily.postpone" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                profile: String,
                idempotency_key: String,
                occurrence_id: String,
                expected_revision: String,
                expected_state_version: u64,
                not_before: Option<i64>,
            }
            let p: P = crate::protocol::parse(params.clone())?;
            let _ = (&p.profile, &p.idempotency_key);
            let previous = get(store, &p.occurrence_id).map_err(|_| fault())?;
            if method == "daily.skip"
                && previous
                    .as_ref()
                    .is_some_and(|r| r.profile == profile_name && r.phase == Phase::Skipped)
            {
                result = previous.unwrap().view();
                status = Status::Succeeded;
            } else {
                if p.expected_revision != snapshot.revision {
                    return Err(api(Code::Conflict, "configuration revision changed"));
                }
                let mut row = candidates(store, snapshot, &profile_name, now)
                    .map_err(|_| fault())?
                    .into_iter()
                    .find(|r| r.id == p.occurrence_id)
                    .ok_or_else(|| {
                        api(Code::Conflict, "target is not the next pending occurrence")
                    })?;
                if p.expected_state_version != row.state_version {
                    return Err(api(Code::Conflict, "occurrence state version changed"));
                }
                if method == "daily.postpone" {
                    let due = p
                        .not_before
                        .ok_or_else(|| api(Code::InvalidRequest, "not_before required"))?;
                    if !(row.due_at < due && due < row.expires_at) {
                        return Err(api(
                            Code::InvalidRequest,
                            "postpone requires due < not_before < original expiry",
                        ));
                    }
                    row.due_at = due;
                } else {
                    if p.not_before.is_some() {
                        return Err(api(Code::InvalidRequest, "skip has no not_before"));
                    }
                    row.phase = Phase::Skipped;
                    row.finished_at = Some(now);
                    row.reason = Some("explicit one-shot skip".into());
                }
                row.state_version += 1;
                row.created_at.get_or_insert(now);
                result = row.view();
                facts.push(occurrence_change(store, &row).map_err(|_| fault())?);
                status = Status::Succeeded;
            }
        }
        "daily.run" | "daily.retry" => {
            if !backend_available {
                return Err(api(
                    Code::Unavailable,
                    "daily execution backend is not connected",
                ));
            }
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                profile: String,
                idempotency_key: String,
                expires_at: i64,
                not_before: Option<i64>,
                schedule_id: Option<String>,
                inline: Option<Scheme>,
                occurrence_id: Option<String>,
                expected_revision: Option<String>,
                task_ids: Option<Vec<String>>,
                #[serde(default)]
                preemptible: bool,
                after: Option<compose::AfterSpec>,
            }
            let p: P = crate::protocol::parse(params.clone())?;
            let _ = (&p.profile, &p.idempotency_key);
            let due = p.not_before.unwrap_or(now);
            if p.expires_at <= now.max(due) || DateTime::from_timestamp(p.expires_at, 0).is_none() {
                return Err(api(
                    Code::InvalidRequest,
                    "expiry must be after now and not_before",
                ));
            }
            let mut inherited = None;
            let (mut definition, source, selected, retry_of) = if method == "daily.retry" {
                if p.preemptible || p.after.is_some() {
                    return Err(api(
                        Code::InvalidRequest,
                        "daily.retry does not support after or preemptible=true",
                    ));
                }
                if p.inline.is_some() || p.schedule_id.is_some() {
                    return Err(api(
                        Code::InvalidRequest,
                        "retry selects failed task IDs, not a new definition",
                    ));
                }
                let origin = get(
                    store,
                    p.occurrence_id
                        .as_deref()
                        .ok_or_else(|| api(Code::InvalidRequest, "occurrence_id required"))?,
                )
                .map_err(|_| fault())?
                .filter(|r| r.profile == profile_name)
                .ok_or_else(|| api(Code::NotFound, "failed occurrence not found"))?;
                if !matches!(origin.phase, Phase::Failed | Phase::Expired)
                    || origin.revision != snapshot.revision
                    || p.expected_revision.as_deref() != Some(snapshot.revision.as_str())
                    || !origin
                        .business
                        .iter()
                        .any(|b| b.status == BusinessState::Failed)
                {
                    return Err(api(
                        Code::Conflict,
                        "only final explicit failure at the current revision can be retried",
                    ));
                }
                let selected = p
                    .task_ids
                    .clone()
                    .filter(|v| !v.is_empty() && v.iter().collect::<BTreeSet<_>>().len() == v.len())
                    .ok_or_else(|| {
                        api(Code::InvalidRequest, "nonempty unique task_ids required")
                    })?;
                let eligible: BTreeSet<_> = origin
                    .business
                    .iter()
                    .filter(|b| matches!(b.status, BusinessState::Failed | BusinessState::Pending))
                    .map(|b| b.id.as_str())
                    .collect();
                if !selected.iter().all(|id| eligible.contains(id.as_str())) {
                    return Err(api(
                        Code::Conflict,
                        "selected tasks have no failed or pending evidence",
                    ));
                }
                let ordered = origin
                    .business
                    .iter()
                    .filter(|business| selected.contains(&business.id))
                    .map(|business| business.id.clone())
                    .collect();
                inherited = Some(origin.clone());
                let mut definition = origin.definition;
                definition.frozen = false;
                definition.files.clear();
                (definition, Source::ManualRetry, ordered, Some(origin.id))
            } else {
                if p.occurrence_id.is_some()
                    || p.task_ids.is_some()
                    || p.expected_revision.is_some()
                    || p.schedule_id.is_some() == p.inline.is_some()
                {
                    return Err(api(
                        Code::InvalidRequest,
                        "provide exactly one schedule_id or inline definition",
                    ));
                }
                let inline_id = p.inline.as_ref().map(|scheme| scheme.id.clone());
                let schedule = if let Some(name) = p.schedule_id {
                    let scheme = schedule_id(&profile_name, &name);
                    let mut owned = snapshot
                        .config
                        .schedules
                        .iter()
                        .filter(|s| s.profiles.contains(&profile_name));
                    owned
                        .clone()
                        .find(|s| s.id == scheme)
                        .or_else(|| owned.find(|s| s.id == name))
                        .cloned()
                        .ok_or_else(|| {
                            api(Code::InvalidRequest, "schedule does not belong to profile")
                        })?
                } else {
                    inline(snapshot, config_path, &profile_name, p.inline.unwrap(), &id)
                        .map_err(|_| api(Code::InvalidRequest, "invalid inline daily definition"))?
                };
                (
                    Definition {
                        profile: bound_profile(snapshot, &profile_name, schedule.emulator()),
                        inline_id,
                        schedule,
                        files: Vec::new(),
                        frozen: false,
                    },
                    Source::Temporary,
                    Vec::new(),
                    None,
                )
            };
            let prerequisite = p
                .after
                .as_ref()
                .map(|after| compose::resolve_after(store, snapshot, after))
                .transpose()?;
            let directory = state_root.join("daily-inputs").join(&id);
            freeze(&mut definition, &directory)
                .map_err(|_| api(Code::Unavailable, "daily input files cannot be frozen"))?;
            let row = Occurrence {
                commerce_resume: Default::default(),
                cleared_this_run: Default::default(),
                audit: None,
                repair_resume: None,
                after_audit: None,
                prepared_rosters: Default::default(),
                id: format!("temporary-{id}"),
                schedule_id: definition.schedule.id.clone(),
                profile: profile_name.clone(),
                revision: snapshot.revision.clone(),
                source,
                scheduled_at: due,
                due_at: due,
                expires_at: p.expires_at,
                state_version: 0,
                phase: Phase::Pending,
                preemptible: p.preemptible,
                queue_order: None,
                yielded_to_schedule: None,
                override_id: None,
                round: DailyRound::Full,
                queue: None,
                configured_ids: ordered_ids(&definition.schedule),
                business_manifest: inherited
                    .as_ref()
                    .map(|r| r.business_manifest.clone())
                    .unwrap_or_default(),
                activity_scope: inherited.as_ref().and_then(|r| r.activity_scope.clone()),
                diagnostics: Vec::new(),
                definition,
                operation_id: Some(id.clone()),
                attempt_id: None,
                retry_number: 0,
                selected_ids: selected.clone(),
                business: inherited
                    .map(|r| {
                        r.business
                            .into_iter()
                            .filter(|business| {
                                selected.contains(&business.id)
                                    || matches!(
                                        business.status,
                                        BusinessState::Completed | BusinessState::Skipped
                                    )
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                reason: None,
                retry_of,
                created_at: Some(now),
                started_at: None,
                finished_at: None,
                attempts: Vec::new(),
            };
            if let Some((after, bound)) = p.after.zip(prerequisite) {
                return compose::arm(
                    store,
                    snapshot,
                    id,
                    params,
                    after,
                    bound,
                    compose::Action::Daily(Box::new(row)),
                    now,
                );
            }
            result = row.view();
            facts.push(occurrence_change(store, &row).map_err(|_| fault())?);
            status = Status::Queued;
        }
        "infrast.orundum.request" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct P {
                profile: String,
                idempotency_key: String,
            }
            let p: P = crate::protocol::parse(params.clone())?;
            let _ = (&p.profile, &p.idempotency_key);
            let scheduled_schemes: BTreeSet<_> = snapshot
                .config
                .queues
                .iter()
                .filter(|q| q.enabled)
                .flat_map(|q| &q.members)
                .filter(|m| m.profile == profile_name)
                .map(|m| schedule_id(&m.profile, &m.schedule))
                .collect();
            if !snapshot.config.schedules.iter().any(|s| {
                s.profiles.contains(&profile_name)
                    && (s.enabled || scheduled_schemes.contains(&s.id))
                    && s.tasks.iter().any(|t| {
                        t.enabled
                            && t.task_type == "Infrast"
                            && t.strategy == Strategy::Expert
                            && t.files.contains_key("orundum")
                    })
            }) {
                return Err(api(
                    Code::InvalidRequest,
                    "profile has no enabled expert orundum definition",
                ));
            }
            let existing = intent(store, &profile_name).map_err(|_| fault())?;
            if let Some(existing) = existing {
                result = json!(existing);
            } else {
                let value = Intent {
                    intent_id: crate::random_id(),
                    profile: profile_name.clone(),
                    status: "pending".into(),
                    requested_at: now,
                    attempt_id: None,
                    business_id: None,
                    applied_at: None,
                    evidence: Vec::new(),
                };
                result = json!(value);
                facts.push(
                    change(store, "daily.intent", &profile_name, result.clone())
                        .map_err(|_| fault())?,
                );
            }
            status = Status::Succeeded;
        }
        _ => return Err(api(Code::NotFound, "daily control unavailable")),
    }
    let operation = fresh_operation(
        now,
        id.clone(),
        method,
        Some(profile_name),
        key,
        &snapshot.revision,
        params,
        status,
        Some(result),
    );
    operations.push(operation);
    commit(store, &facts, &operations, &[]).map_err(|_| fault())?;
    Ok(json!({"operation_id":id,"accepted":true}))
}
