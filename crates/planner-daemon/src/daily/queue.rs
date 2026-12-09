//! One admission freezes an ordered batch. Its open occurrences are the durable queue.
use super::definition::{bound_profile, freeze, new_occurrence};
use super::model::{DailyRound, Occurrence, Phase, Source};
use super::storage::{
    change, commit, duplicate, fresh_operation, get, identity, occurrence_change,
};
use super::timetable::{applicable, last_trigger, latest_time, next_time, trigger_change};
use super::{api, audit, compose, fault};
use crate::Result;
use crate::protocol::{ApiError, Code, Reply};
use chrono::DateTime;
use planner_core::config::Snapshot;
use planner_core::state::{FactChange, OperationChange, Status, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use planner_core::config::{Queue, workspace::schedule_id};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Membership {
    pub queue_id: Option<String>,
    pub batch_id: String,
    pub position: usize,
    pub schedule_id: String,
    pub scheme: String,
    pub rounds: u8,
}

pub(super) struct Heads(BTreeMap<String, (bool, String)>);

impl Heads {
    pub(super) fn admits(&self, row: &Occurrence) -> bool {
        let device = device(row);
        self.0
            .get(&device)
            .is_none_or(|(preemptible, id)| id == &row.id || *preemptible && !row.preemptible)
    }
}

pub(crate) fn device(row: &Occurrence) -> String {
    planner_runtime::mumu::name_key(
        row.definition
            .profile
            .as_ref()
            .map_or(row.profile.as_str(), |p| p.emulator_name()),
    )
}

pub(super) fn heads(rows: &[Occurrence], now: i64) -> Result<Heads> {
    let mut first = BTreeMap::new();
    for row in rows {
        let Some(member) = &row.queue else { continue };
        if row.phase.terminal()
            || row.phase == Phase::AwaitingAudit
            || row.scheduled_at > now
            || row.expires_at <= now
        {
            continue;
        }
        // All members enter the queue in one transaction. Counted failures move
        // past first tries and earlier retries, while the two rounds stay distinct.
        let rank = (
            row.queue_order.unwrap_or(i64::MAX),
            row.preemptible,
            row.scheduled_at,
            row.created_at,
            &member.batch_id,
            !row.prioritizes_infrast(now)?,
            row.retry_number,
            member.position,
        );
        let head = first.entry(device(row)).or_insert((rank, &row.id));
        if rank < head.0 {
            *head = (rank, &row.id);
        }
    }
    Ok(Heads(
        first
            .into_iter()
            .map(|(device, (rank, id))| (device, (rank.1, id.clone())))
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    queue_id: Option<String>,
    schedule_id: Option<String>,
    idempotency_key: String,
    not_before: Option<i64>,
    expires_at: i64,
    #[serde(default)]
    preemptible: bool,
    after: Option<compose::AfterSpec>,
}

pub fn run(store: &mut Store, snapshot: &Snapshot, root: &Path, params: Value, now: i64) -> Reply {
    run_batch(store, snapshot, root, "queue.run", params, now)
}

pub fn run_batch(
    store: &mut Store,
    snapshot: &Snapshot,
    root: &Path,
    action: &'static str,
    params: Value,
    now: i64,
) -> Reply {
    if let Some(ack) = duplicate(store, action, &params)? {
        return Ok(ack);
    }
    let request: Run = crate::protocol::parse(params.clone())?;
    let due = request.not_before.unwrap_or(now);
    if request.expires_at <= due.max(now)
        || DateTime::from_timestamp(request.expires_at, 0).is_none()
    {
        return Err(api(
            Code::InvalidRequest,
            "queue expiry must follow its start",
        ));
    }
    if action != "schedule.run" && request.after.is_some() {
        return Err(api(Code::InvalidRequest, "after requires schedule.run"));
    }
    let (id, by_schedule) = match (action, request.queue_id, request.schedule_id) {
        ("queue.run", Some(id), None) => (id, false),
        ("schedule.run", None, Some(id)) => (id, true),
        _ => {
            return Err(api(
                Code::InvalidRequest,
                "supply the identifier for this method",
            ));
        }
    };
    let queue = if by_schedule {
        snapshot
            .config
            .queues
            .iter()
            .find(|q| q.id == id)
            .ok_or_else(|| api(Code::NotFound, "schedule not found"))?
    } else {
        let mut choices = snapshot
            .config
            .queues
            .iter()
            .filter(|q| q.template_id() == Some(id.as_str()));
        let queue = choices
            .next()
            .ok_or_else(|| api(Code::NotFound, "queue not found"))?;
        if choices.next().is_some() {
            return Err(api(
                Code::InvalidRequest,
                "choose a schedule for this reusable queue",
            ));
        }
        queue
    };
    if !queue.members.iter().any(|m| {
        snapshot
            .config
            .profiles
            .iter()
            .any(|p| p.name == m.profile && p.enabled)
    }) {
        return Err(api(
            Code::InvalidRequest,
            "schedule has no enabled accounts",
        ));
    }
    let prerequisite = request
        .after
        .as_ref()
        .map(|after| compose::resolve_after(store, snapshot, after))
        .transpose()?;
    let batch = crate::random_id();
    let prepared = Batch {
        id: batch.clone(),
        due,
        expires: request.expires_at,
        now,
        preemptible: request.preemptible,
    }
    .prepare(snapshot, queue, Some(root))
    .map_err(|_| batch_unavailable())?;
    if let Some((after, bound)) = request.after.zip(prerequisite) {
        return compose::arm(
            store,
            snapshot,
            batch,
            params,
            after,
            bound,
            compose::Action::Schedule(prepared),
            now,
        );
    }
    let (facts, operations, result) = prepared
        .admission(store, action, request.idempotency_key, params, now)
        .map_err(|_| batch_unavailable())?;
    commit(store, &facts, &operations, &[("queue", result)]).map_err(|_| batch_unavailable())?;
    Ok(json!({"operation_id":batch,"accepted":true}))
}

fn batch_unavailable() -> ApiError {
    api(
        Code::Unavailable,
        "queue could not freeze or persist all members",
    )
}

struct Batch {
    id: String,
    due: i64,
    expires: i64,
    now: i64,
    preemptible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PreparedBatch {
    pub(super) id: String,
    pub(super) schedule_id: String,
    queue_id: Option<String>,
    pub(super) expires_at: i64,
    pub(super) rows: Vec<Occurrence>,
}

impl Batch {
    fn prepare(
        self,
        snapshot: &Snapshot,
        queue: &Queue,
        root: Option<&Path>,
    ) -> Result<PreparedBatch> {
        let inputs = if let Some(root) = root {
            let directory = root.join("daily-inputs");
            fs::create_dir_all(&directory)?;
            Some(
                tempfile::Builder::new()
                    .prefix("queue-")
                    .tempdir_in(directory)?,
            )
        } else {
            None
        };
        let mut rows = Vec::new();
        for (position, member) in queue.members.iter().enumerate() {
            let id = schedule_id(&member.profile, &member.schedule);
            let schedule = snapshot
                .config
                .schedules
                .iter()
                .find(|s| s.id == id)
                .ok_or("queue schedule missing")?;
            let profile = bound_profile(snapshot, &member.profile, Some(&queue.route.emulator))
                .ok_or("queue profile missing")?;
            if !profile.enabled {
                continue;
            }
            let mut row = new_occurrence(
                schedule,
                &member.profile,
                &snapshot.revision,
                self.due,
                self.expires,
            );
            let operation = crate::random_id();
            row.id = format!("temporary-{operation}");
            row.source = if root.is_some() {
                Source::Temporary
            } else {
                Source::Periodic
            };
            row.preemptible = self.preemptible;
            row.created_at = Some(self.now);
            row.definition.profile = Some(profile);
            row.definition.schedule.timetable = Some(
                planner_core::config::workspace::planning::TimetableBinding {
                    id: queue.id.clone(),
                    emulator: queue.route.emulator.clone(),
                    scheme: member.schedule.clone(),
                },
            );
            row.queue = Some(Membership {
                queue_id: queue.template_id().map(str::to_owned),
                schedule_id: queue.id.clone(),
                scheme: member.schedule.clone(),
                rounds: queue.route.rounds,
                batch_id: self.id.clone(),
                position,
            });
            row.operation_id = Some(operation);
            if let Some(inputs) = &inputs {
                freeze(
                    &mut row.definition,
                    &inputs.path().join(position.to_string()),
                )?;
            }
            rows.push(row);
        }
        if let Some(inputs) = inputs {
            let _ = inputs.keep();
        }
        Ok(PreparedBatch {
            id: self.id,
            schedule_id: queue.id.clone(),
            queue_id: queue.template_id().map(str::to_owned),
            expires_at: self.expires,
            rows,
        })
    }
}

impl PreparedBatch {
    pub(super) fn admission(
        self,
        store: &Store,
        action: &str,
        key: String,
        params: Value,
        now: i64,
    ) -> Result<(Vec<FactChange>, Vec<OperationChange>, Value)> {
        let mut members = Vec::new();
        let mut facts = Vec::new();
        let mut operations = Vec::new();
        let revision = self.rows.first().ok_or("batch is empty")?.revision.clone();
        for row in self.rows {
            let member = row.queue.as_ref().ok_or("batch member binding missing")?;
            let operation = row
                .operation_id
                .clone()
                .ok_or("batch member operation missing")?;
            members.push(
                json!({"profile":row.profile,"scheme":member.scheme,"occurrence_id":row.id,"operation_id":operation}),
            );
            operations.push(fresh_operation(
                now,
                operation,
                "daily.run",
                Some(row.profile.clone()),
                format!("queue-member:{}:{}", self.id, member.position),
                &row.revision,
                json!({"queue":row.queue,"profile":row.profile}),
                Status::Queued,
                Some(row.view()),
            ));
            facts.push(occurrence_change(store, &row)?);
        }
        let result = json!({"batch_id":self.id,"schedule_id":self.schedule_id,"queue_id":self.queue_id,"members":members});
        operations.push(fresh_operation(
            now,
            self.id,
            action,
            None,
            key,
            &revision,
            params,
            Status::Succeeded,
            Some(result.clone()),
        ));
        Ok((facts, operations, result))
    }
}

pub fn get_batch(store: &Store, params: Value, now: i64) -> Reply {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Query {
        batch_id: String,
    }
    let query: Query = crate::protocol::parse(params)?;
    let mut batch = store
        .get(&query.batch_id)?
        .filter(|op| {
            matches!(
                op.request.action.as_str(),
                "queue.run" | "schedule.run" | "queue.scheduled"
            )
        })
        .and_then(|op| op.result)
        .ok_or_else(|| api(Code::NotFound, "queue batch not found"))?;
    let mut steps = Vec::new();
    for member in batch["members"].as_array_mut().ok_or_else(fault)? {
        let row = get(store, member["occurrence_id"].as_str().ok_or_else(fault)?)
            .map_err(|_| fault())?
            .ok_or_else(fault)?;
        if !row.phase.terminal() && row.phase != Phase::AwaitingAudit {
            let position = row.queue.as_ref().ok_or_else(fault)?.position;
            let base = row
                .prioritizes_infrast(if row.scheduled_at > now {
                    row.scheduled_at
                } else {
                    now
                })
                .map_err(|_| fault())?;
            let mut push = |base: bool, retry: u32, phase: Phase| {
                let round = if row.queue.as_ref().is_some_and(|q| q.rounds == 1) {
                    "full"
                } else if base {
                    "infrast"
                } else {
                    "remaining"
                };
                steps.push(((!base, retry, position),json!({"profile":row.profile,"occurrence_id":row.id,"round":round,"retry_number":retry,"status":phase})));
            };
            push(base, row.retry_number, row.phase);
            let later = match &row.round {
                DailyRound::Full if base => {
                    let ids = row.infrast_ids();
                    applicable(&row, row.scheduled_at)
                        .map_err(|_| fault())?
                        .iter()
                        .any(|id| !ids.contains(id))
                }
                DailyRound::Infrast { remaining } => {
                    !remaining.is_empty()
                        || row
                            .repair_resume
                            .as_ref()
                            .is_some_and(|resume| !resume.phase.terminal())
                }
                _ => false,
            };
            if later {
                push(false, 0, Phase::Pending);
            }
        }
        member["infrast_audit"] = json!(row.audit.as_ref().map(audit::Audit::view));
        member["status"] = json!(row.phase);
        member["round"] = json!(row.round.name());
        member["retry_number"] = json!(row.retry_number);
        member["reason"] = json!(row.reason);
        member["preemptible"] = json!(row.preemptible);
        if let Some(label) = &row.yielded_to_schedule {
            member["yielded_to_schedule"] = json!(label);
        }
        if let Some(id) = &row.override_id {
            member["override_id"] = json!(id);
        }
    }
    steps.sort_by_key(|(rank, _)| *rank);
    batch["steps"] = Value::Array(steps.into_iter().map(|(_, step)| step).collect());
    Ok(batch)
}

pub(super) fn advance(
    store: &mut Store,
    snapshot: &Snapshot,
    overrides: &mut compose::Overrides<'_>,
    now: i64,
) -> Result<()> {
    for queue in snapshot.config.queues.iter().filter(|q| q.enabled) {
        let key = format!("queue:{}:{}", snapshot.revision, queue.id);
        let cursor = store.fact("daily.cursor", &key)?;
        let next = cursor.as_ref().and_then(|f| f.value["next_at"].as_i64());
        if next.is_some_and(|t| t > now) {
            continue;
        }
        let first = next.unwrap_or(next_time(&queue.times, &queue.weekdays, now, true)?);
        let future = next_time(&queue.times, &queue.weekdays, now, false)?;
        let change = change(
            store,
            "daily.cursor",
            &key,
            json!({"next_at":future,"revision":snapshot.revision}),
        )?;
        if first <= now {
            let due = latest_time(&queue.times, &queue.weekdays, now)?;
            let id = identity(&queue.id, "queue", due);
            if store.get(&id)?.is_some()
                || last_trigger(store, &queue.id)?.is_some_and(|last| last >= due)
                || !queue.members.iter().any(|m| {
                    snapshot
                        .config
                        .profiles
                        .iter()
                        .any(|p| p.name == m.profile && p.enabled)
                })
            {
                commit(store, &[change], &[], &[])?;
                continue;
            }
            let mut batch = Batch {
                id: id.clone(),
                due,
                expires: future,
                now,
                preemptible: false,
            }
            .prepare(snapshot, queue, None)?;
            let mut facts = vec![change, trigger_change(store, &queue.id, due)?];
            for row in &mut batch.rows {
                overrides.apply(row);
            }
            facts.extend(overrides.take_removals());
            let params =
                json!({"queue_id":queue.template_id(),"schedule_id":queue.id,"scheduled_at":due});
            let (rows, operations, result) =
                batch.admission(store, "queue.scheduled", id, params, now)?;
            facts.extend(rows);
            commit(store, &facts, &operations, &[("queue", result)])?;
        } else {
            commit(store, &[change], &[], &[])?;
        }
    }
    Ok(())
}

fn emulator_display_name(row: &Occurrence) -> String {
    row.definition
        .profile
        .as_ref()
        .map_or_else(|| row.profile.clone(), |p| p.emulator_name().to_owned())
}

fn live_queue_rank(
    row: &Occurrence,
    now: i64,
) -> (
    i64,
    bool,
    bool,
    bool,
    i64,
    i64,
    Option<i64>,
    String,
    usize,
    String,
) {
    let batch_id = row
        .queue
        .as_ref()
        .map(|m| m.batch_id.clone())
        .unwrap_or_default();
    let position = row.queue.as_ref().map_or(usize::MAX, |m| m.position);
    let not_infrast_first = !row.prioritizes_infrast(now).unwrap_or(false);
    (
        row.queue_order.unwrap_or(i64::MAX),
        row.preemptible,
        row.queue.is_none(),
        row.repair_resume.is_none() && not_infrast_first,
        row.due_at,
        row.scheduled_at,
        row.created_at,
        batch_id,
        position,
        row.id.clone(),
    )
}

fn is_queued_live_phase(phase: Phase) -> bool {
    matches!(phase, Phase::Pending | Phase::RetryWaiting)
}

fn live_item_view(row: &Occurrence) -> Value {
    let scheme = row
        .queue
        .as_ref()
        .map(|m| m.scheme.as_str())
        .or_else(|| {
            row.definition
                .schedule
                .timetable
                .as_ref()
                .map(|t| t.scheme.as_str())
        })
        .or(row.definition.inline_id.as_deref())
        .unwrap_or(row.schedule_id.as_str());
    json!({
        "occurrence_id": row.id,
        "profile": row.profile,
        "emulator": emulator_display_name(row),
        "schedule_id": row.schedule_id,
        "scheme": scheme,
        "source": row.source,
        "phase": row.phase,
        "round": row.round.name(),
        "preemptible": row.preemptible,
        "queue_order": row.queue_order,
        "batch_id": row.queue.as_ref().map(|m| m.batch_id.as_str()),
        "batch_schedule_id": row.queue.as_ref().map(|m| m.schedule_id.as_str()),
        "position": row.queue.as_ref().map(|m| m.position),
        "due_at": row.due_at,
        "scheduled_at": row.scheduled_at,
        "expires_at": row.expires_at,
        "retry_number": row.retry_number,
        "state_version": row.state_version,
        "revision": row.revision,
    })
}

pub fn list_live(store: &Store, now: i64) -> Reply {
    let rows = super::storage::active_rows(store).map_err(|_| fault())?;
    let mut by_device: BTreeMap<String, (String, Vec<Occurrence>, Vec<Occurrence>)> =
        BTreeMap::new();
    for row in rows {
        if row.phase.terminal() || row.phase == Phase::AwaitingAudit {
            continue;
        }
        let key = device(&row);
        let display = emulator_display_name(&row);
        let entry = by_device
            .entry(key)
            .or_insert_with(|| (display, Vec::new(), Vec::new()));
        if matches!(row.phase, Phase::Preparing | Phase::Running) {
            entry.1.push(row);
        } else if is_queued_live_phase(row.phase) {
            entry.2.push(row);
        }
    }
    let mut emulators = Vec::new();
    for (_, (name, mut running, mut queued)) in by_device {
        running.sort_by_key(|r| (r.started_at.unwrap_or(i64::MAX), r.id.clone()));
        queued.sort_by_key(|r| live_queue_rank(r, now));
        emulators.push(json!({
            "emulator": name,
            "running": running.iter().map(live_item_view).collect::<Vec<_>>(),
            "queued": queued.iter().map(live_item_view).collect::<Vec<_>>(),
        }));
    }
    Ok(json!({ "emulators": emulators }))
}

pub fn reorder(store: &mut Store, params: Value, now: i64) -> Reply {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Params {
        occurrence_id: String,
        direction: String,
    }
    let p: Params = crate::protocol::parse(params)?;
    if !matches!(p.direction.as_str(), "up" | "down" | "top") {
        return Err(api(
            Code::InvalidRequest,
            "direction must be one of up, down, top",
        ));
    }
    let target = get(store, &p.occurrence_id)
        .map_err(|_| fault())?
        .ok_or_else(|| api(Code::NotFound, "queued occurrence not found"))?;
    if !is_queued_live_phase(target.phase) {
        return Err(api(
            Code::Conflict,
            "only queued or retry-waiting occurrences can be reordered",
        ));
    }
    let dev = device(&target);
    let mut siblings: Vec<Occurrence> = super::storage::active_rows(store)
        .map_err(|_| fault())?
        .into_iter()
        .filter(|r| is_queued_live_phase(r.phase) && device(r) == dev)
        .collect();
    siblings.sort_by_key(|r| live_queue_rank(r, now));
    let Some(idx) = siblings.iter().position(|r| r.id == p.occurrence_id) else {
        return Err(api(Code::NotFound, "queued occurrence not found"));
    };
    match p.direction.as_str() {
        "up" if idx > 0 => siblings.swap(idx, idx - 1),
        "down" if idx + 1 < siblings.len() => siblings.swap(idx, idx + 1),
        "top" if idx > 0 => {
            let item = siblings.remove(idx);
            siblings.insert(0, item);
        }
        _ => {}
    }
    let mut facts = Vec::with_capacity(siblings.len());
    for (pos, mut row) in siblings.into_iter().enumerate() {
        row.queue_order = Some(pos as i64);
        row.state_version = row.state_version.saturating_add(1);
        facts.push(occurrence_change(store, &row).map_err(|_| fault())?);
    }
    commit(store, &facts, &[], &[]).map_err(|_| fault())?;
    list_live(store, now)
}

pub fn set_preemptible(store: &mut Store, params: Value, now: i64) -> Reply {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Params {
        occurrence_id: String,
        preemptible: bool,
    }
    let p: Params = crate::protocol::parse(params)?;
    let mut row = get(store, &p.occurrence_id)
        .map_err(|_| fault())?
        .ok_or_else(|| api(Code::NotFound, "occurrence not found"))?;
    if !is_queued_live_phase(row.phase) {
        return Err(api(
            Code::Conflict,
            "preemptible can only be changed while queued",
        ));
    }
    row.preemptible = p.preemptible;
    row.state_version = row.state_version.saturating_add(1);
    let fact = occurrence_change(store, &row).map_err(|_| fault())?;
    commit(store, &[fact], &[], &[]).map_err(|_| fault())?;
    Ok(json!({
        "occurrence_id": row.id,
        "preemptible": row.preemptible,
        "queue": list_live(store, now)?,
    }))
}

pub fn cancel_batch(
    store: &mut Store,
    params: Value,
    now: i64,
) -> std::result::Result<(Value, Vec<String>), ApiError> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Params {
        batch_id: String,
    }
    let p: Params = crate::protocol::parse(params)?;
    let members: Vec<Occurrence> = super::storage::active_rows(store)
        .map_err(|_| fault())?
        .into_iter()
        .filter(|r| {
            !r.phase.terminal() && r.queue.as_ref().is_some_and(|m| m.batch_id == p.batch_id)
        })
        .collect();
    if members.is_empty() {
        return Err(api(Code::NotFound, "no active queued members for batch"));
    }
    let mut cancelled = 0usize;
    let mut targets = Vec::new();
    for row in members {
        if let Ok(target) = super::stop(store, &row.profile, &row.id, now) {
            cancelled += 1;
            if let Some(t) = target {
                targets.push(t);
            }
        }
    }
    Ok((
        json!({ "batch_id": p.batch_id, "cancelled": cancelled }),
        targets,
    ))
}
