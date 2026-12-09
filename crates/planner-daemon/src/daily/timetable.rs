//! Evaluate recurring slots, advance schedules and find dispatch candidates.
use super::definition::{bound_profile, new_occurrence};
use super::model::{Occurrence, Phase, Source};
use super::storage::{
    active_rows, change, commit, get, identity, occurrence_change, op_change, paused,
};
use super::{audit, compose, queue};
use crate::Result;
use chrono::{DateTime, Datelike, Duration, TimeZone};
use planner_core::config::{Schedule, Snapshot};
use planner_core::state::{FactChange, Status, Store};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

pub fn next_after(schedule: &Schedule, now: i64, inclusive: bool) -> Result<i64> {
    next_time(&schedule.times, &schedule.weekdays, now, inclusive)
}
pub(super) fn next_time(
    times: &[String],
    weekdays: &[u8],
    now: i64,
    inclusive: bool,
) -> Result<i64> {
    let current = DateTime::from_timestamp(now, 0)
        .ok_or("invalid schedule timestamp")?
        .with_timezone(&chrono_tz::Asia::Shanghai);
    let mut times = times
        .iter()
        .map(|s| planner_core::config::parse_time(s))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    times.sort();
    for offset in 0..8 {
        let day = current.date_naive() + Duration::days(offset);
        if !weekdays.contains(&(day.weekday().number_from_monday() as u8)) {
            continue;
        }
        for time in &times {
            let due = chrono_tz::Asia::Shanghai
                .from_local_datetime(&day.and_time(*time))
                .single()
                .ok_or("ambiguous schedule time")?
                .timestamp();
            if due > now || inclusive && due == now {
                return Ok(due);
            }
        }
    }
    Err("schedule has no next opportunity".into())
}
fn latest_before(schedule: &Schedule, now: i64) -> Result<i64> {
    latest_time(&schedule.times, &schedule.weekdays, now)
}
pub(super) fn latest_time(times: &[String], weekdays: &[u8], now: i64) -> Result<i64> {
    let current = DateTime::from_timestamp(now, 0)
        .ok_or("invalid timestamp")?
        .with_timezone(&chrono_tz::Asia::Shanghai);
    let mut best = None;
    for offset in 0..8 {
        let day = current.date_naive() - Duration::days(offset);
        if !weekdays.contains(&(day.weekday().number_from_monday() as u8)) {
            continue;
        }
        for time in times {
            let t = planner_core::config::parse_time(time)?;
            let due = chrono_tz::Asia::Shanghai
                .from_local_datetime(&day.and_time(t))
                .single()
                .ok_or("ambiguous schedule")?
                .timestamp();
            if due <= now {
                best = Some(best.map_or(due, |old: i64| old.max(due)));
            }
        }
        if best.is_some() {
            break;
        }
    }
    best.ok_or_else(|| "no previous opportunity".into())
}
fn periodic(schedule: &Schedule, profile: &str, revision: &str, due: i64) -> Result<Occurrence> {
    Ok(new_occurrence(
        schedule,
        profile,
        revision,
        due,
        next_after(schedule, due, false)?,
    ))
}
pub fn candidates(
    store: &Store,
    snapshot: &Snapshot,
    name: &str,
    now: i64,
) -> Result<Vec<Occurrence>> {
    let existing = active_rows(store)?;
    let mut values = BTreeMap::new();
    for row in &existing {
        if row.profile == name
            && row.source == Source::Periodic
            && row.revision == snapshot.revision
            && row.phase == Phase::Pending
            && row.expires_at > now
        {
            values.insert(row.id.clone(), row.clone());
        }
    }
    for schedule in &snapshot.config.schedules {
        if !schedule.enabled || !schedule.profiles.iter().any(|p| p == name) {
            continue;
        }
        let mut due = next_after(schedule, now, true)?;
        for _ in 0..4096 {
            let mut row = periodic(schedule, name, &snapshot.revision, due)?;
            row.definition.profile = bound_profile(snapshot, name, schedule.emulator());
            if let Some(previous) = get(store, &row.id)? {
                if previous.phase == Phase::Pending && previous.revision == snapshot.revision {
                    values.insert(row.id, previous);
                    break;
                }
            } else if !timetable_fired(store, schedule, due)? {
                values.insert(row.id.clone(), row);
                break;
            }
            due = next_after(schedule, due, false)?;
        }
    }
    let mut values: Vec<_> = values.into_values().collect();
    values.sort_by_key(|r| (r.due_at, r.id.clone()));
    let first = values.first().map(|r| r.due_at);
    Ok(values
        .into_iter()
        .filter(|r| Some(r.due_at) == first)
        .collect())
}

pub fn upcoming_for_profile(
    store: &Store,
    snapshot: &Snapshot,
    name: &str,
    now: i64,
    schedule_candidates: &[Occurrence],
) -> Result<Vec<serde_json::Value>> {
    let mut items: Vec<(i64, usize, String, serde_json::Value)> = Vec::new();
    for occ in schedule_candidates {
        items.push((
            occ.due_at,
            1,
            occ.schedule_id.clone(),
            json!({
                "kind": "schedule",
                "due_at": occ.due_at,
                "schedule_id": occ.schedule_id,
                "queue_id": null,
                "scheme": occ.definition.schedule.id,
                "position": 1,
                "total_members": 1,
                "controllable": true,
            }),
        ));
    }
    let profile_enabled = snapshot
        .config
        .profiles
        .iter()
        .any(|p| p.name == name && p.enabled);
    if profile_enabled {
        for queue in snapshot.config.queues.iter().filter(|q| q.enabled) {
            let enabled_members: Vec<_> = queue
                .members
                .iter()
                .filter(|m| {
                    snapshot
                        .config
                        .profiles
                        .iter()
                        .any(|p| p.name == m.profile && p.enabled)
                })
                .collect();
            let total = enabled_members.len();
            for (idx, member) in enabled_members.iter().enumerate() {
                if member.profile != name {
                    continue;
                }
                let mut due = next_time(&queue.times, &queue.weekdays, now, true)?;
                if last_trigger(store, &queue.id)?.is_some_and(|last| last >= due)
                    || store.get(&identity(&queue.id, "queue", due))?.is_some()
                {
                    due = next_time(&queue.times, &queue.weekdays, due, false)?;
                }
                items.push((
                    due,
                    idx + 1,
                    queue.id.clone(),
                    json!({
                        "kind": "queue",
                        "due_at": due,
                        "schedule_id": queue.id,
                        "queue_id": queue.template_id(),
                        "scheme": member.schedule,
                        "position": idx + 1,
                        "total_members": total,
                        "controllable": false,
                    }),
                ));
            }
        }
    }
    items.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
    Ok(items.into_iter().map(|(_, _, _, v)| v).collect())
}
pub(super) fn applicable(row: &Occurrence, now: i64) -> Result<Vec<String>> {
    if !row.selected_ids.is_empty() {
        return Ok(row.selected_ids.clone());
    }
    let _ = DateTime::from_timestamp(now, 0).ok_or("invalid time")?;
    Ok(row
        .definition
        .schedule
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.enabled)
        .map(|(i, _)| format!("task:{i}"))
        .collect())
}
// A timetable can change between a single occurrence and a batch at the same clock tick.
pub(super) fn last_trigger(store: &Store, id: &str) -> Result<Option<i64>> {
    Ok(store
        .fact("planning.last_trigger", id)?
        .and_then(|f| f.value.as_i64()))
}
pub(super) fn timetable_fired(store: &Store, schedule: &Schedule, due: i64) -> Result<bool> {
    let Some(timer) = &schedule.timetable else {
        return Ok(false);
    };
    Ok(
        last_trigger(store, &timer.id)?.is_some_and(|last| last >= due)
            || store.get(&identity(&timer.id, "queue", due))?.is_some(),
    )
}
pub(super) fn trigger_change(store: &Store, id: &str, due: i64) -> Result<FactChange> {
    change(store, "planning.last_trigger", id, json!(due))
}

/// Actor tick only. Claims/cursors are never updated by query helpers.
pub fn advance(store: &mut Store, snapshot: Option<&Snapshot>, now: i64) -> Result<()> {
    advance_inner(store, snapshot, None, now)
}

pub fn advance_with_paths(
    store: &mut Store,
    snapshot: Option<&Snapshot>,
    config_path: &Path,
    state_root: &Path,
    now: i64,
) -> Result<()> {
    advance_inner(store, snapshot, Some((config_path, state_root)), now)
}

fn advance_inner(
    store: &mut Store,
    snapshot: Option<&Snapshot>,
    paths: Option<(&Path, &Path)>,
    now: i64,
) -> Result<()> {
    let mut overrides = compose::Overrides::load(store, snapshot, paths, now)?;
    let Some(snapshot) = snapshot else {
        return compose::advance_followups(store, now);
    };
    queue::advance(store, snapshot, &mut overrides, now)?;
    let mut changes = Vec::new();
    for mut row in active_rows(store)? {
        if row.source == Source::Periodic
            && row.queue.is_none()
            && !row.admitted_timetable()
            && row.revision != snapshot.revision
            && matches!(row.phase, Phase::Pending | Phase::RetryWaiting)
        {
            row.phase = Phase::Cancelled;
            row.finished_at = Some(now);
            row.reason = Some("configuration revision changed; old control was not rebound".into());
            changes.push(occurrence_change(store, &row)?);
        } else if row.source == Source::Periodic
            && row.queue.is_none()
            && row.phase == Phase::Pending
            && row.revision == snapshot.revision
            && row.attempts.is_empty()
            && row.override_id.is_none()
            && (row.scheduled_at < row.due_at || row.created_at.is_some_and(|at| at < row.due_at))
            && row.due_at <= now
            && now < row.expires_at
            && overrides.apply(&mut row)
        {
            row.state_version += 1;
            changes.push(occurrence_change(store, &row)?);
            changes.extend(overrides.take_removals());
        }
    }
    for schedule in &snapshot.config.schedules {
        if !schedule.enabled {
            continue;
        }
        for profile in &schedule.profiles {
            if !snapshot
                .config
                .profiles
                .iter()
                .any(|p| p.name == *profile && p.enabled)
            {
                continue;
            }
            let key = format!("{}:{}:{}", snapshot.revision, schedule.id, profile);
            let cursor = store.fact("daily.cursor", &key)?;
            let mut next = cursor
                .as_ref()
                .and_then(|f| f.value["next_at"].as_i64())
                .unwrap_or(next_after(schedule, now, true)?);
            if next <= now {
                let due = latest_before(schedule, now)?;
                if due >= next {
                    let mut row = periodic(schedule, profile, &snapshot.revision, due)?;
                    row.definition.profile = bound_profile(snapshot, profile, schedule.emulator());
                    row.created_at = Some(now);
                    let already_admitted = timetable_fired(store, schedule, due)?;
                    if !already_admitted && let Some(timer) = &schedule.timetable {
                        changes.push(trigger_change(store, &timer.id, due)?);
                    }
                    if !already_admitted && get(store, &row.id)?.is_none() {
                        overrides.apply(&mut row);
                        changes.extend(overrides.take_removals());
                        changes.push(occurrence_change(store, &row)?);
                    }
                }
                next = next_after(schedule, now, false)?;
            }
            if cursor.as_ref().and_then(|f| f.value["next_at"].as_i64()) != Some(next) {
                changes.push(change(
                    store,
                    "daily.cursor",
                    &key,
                    json!({"next_at":next,"revision":snapshot.revision}),
                )?);
            }
        }
    }
    if !changes.is_empty() {
        commit(
            store,
            &changes,
            &[],
            &[("daily", json!({"kind":"schedule_advanced","at":now}))],
        )?;
    }
    compose::advance_followups(store, now)
}
pub fn next_wake(store: &Store, snapshot: Option<&Snapshot>, now: i64) -> Result<Option<i64>> {
    let mut deadline = compose::next_wake(store, now)?;
    if let Some(snapshot) = snapshot {
        for (_, fact) in store.facts("daily.cursor")? {
            if fact.value["revision"] == snapshot.revision
                && let Some(at) = fact.value["next_at"].as_i64().filter(|at| *at > now)
            {
                deadline = deadline.into_iter().chain([at]).min();
            }
        }
    }
    for row in active_rows(store)? {
        if let Some(a) = &row.audit
            && a.status == audit::AuditStatus::Waiting
        {
            deadline = deadline
                .into_iter()
                .chain([a.next_at, a.deadline()])
                .filter(|at| *at > now)
                .min();
        }
        if row.phase == Phase::AwaitingAudit && row.expires_at > now {
            deadline = deadline.into_iter().chain([row.expires_at]).min();
        }
        if matches!(row.phase, Phase::Pending | Phase::RetryWaiting) {
            deadline = deadline
                .into_iter()
                .chain([row.due_at, row.expires_at])
                .filter(|at| *at > now)
                .min();
        }
    }
    Ok(deadline)
}

pub fn due(
    store: &mut Store,
    snapshot: Option<&Snapshot>,
    now: i64,
    draining: bool,
    maintenance: bool,
) -> Result<Vec<Occurrence>> {
    due_with_expiry(store, snapshot, now, draining, maintenance).map(|(rows, _)| rows)
}

pub(crate) fn due_with_expiry(
    store: &mut Store,
    snapshot: Option<&Snapshot>,
    now: i64,
    draining: bool,
    maintenance: bool,
) -> Result<(Vec<Occurrence>, bool)> {
    let active = active_rows(store)?;
    let heads = queue::heads(&active, now)?;
    let mut eligible = Vec::new();
    let mut expired = Vec::new();
    let mut operations = Vec::new();
    for mut row in active {
        if !matches!(
            row.phase,
            Phase::AwaitingAudit | Phase::Pending | Phase::RetryWaiting
        ) {
            continue;
        }
        let binding_changed = snapshot.is_some_and(|s| !row.shared_binding_current(s));
        // Waiting for a fresh read holds no device. The execution window still
        // bounds whether a confirmed mismatch may start another in-game action.
        if now >= row.expires_at && row.phase != Phase::AwaitingAudit || binding_changed {
            row.phase = if binding_changed {
                Phase::Cancelled
            } else {
                Phase::Expired
            };
            row.finished_at = Some(now);
            row.reason = Some(
                if binding_changed {
                    "shared emulator login binding changed"
                } else {
                    "original execution window expired"
                }
                .into(),
            );
            expired.push(occurrence_change(store, &row)?);
            if let Some(id) = &row.operation_id {
                operations.push(op_change(
                    store,
                    now,
                    id,
                    if binding_changed {
                        Status::Cancelled
                    } else {
                        Status::Failed
                    },
                    Some(row.view()),
                    row.reason.clone(),
                )?);
            }
            continue;
        }
        if row.phase == Phase::AwaitingAudit
            || row.due_at > now
            || !heads.admits(&row)
            || draining
            || maintenance
            || row.source == Source::Periodic
                && row.queue.is_none()
                && ((!row.admitted_timetable()
                    && snapshot.is_none_or(|s| s.revision != row.revision))
                    || paused(store, &row.profile)?)
        {
            continue;
        }
        eligible.push((row.queue.is_none(), row));
    }
    if !expired.is_empty() {
        commit(store, &expired, &operations, &[])?;
    }
    eligible.sort_by(|(left, a), (right, b)| {
        (
            a.queue_order.unwrap_or(i64::MAX),
            a.preemptible,
            left,
            a.repair_resume.is_none(),
            a.due_at,
            &a.id,
        )
            .cmp(&(
                b.queue_order.unwrap_or(i64::MAX),
                b.preemptible,
                right,
                b.repair_resume.is_none(),
                b.due_at,
                &b.id,
            ))
    });
    Ok((
        eligible.into_iter().map(|(_, row)| row).collect(),
        !expired.is_empty(),
    ))
}
