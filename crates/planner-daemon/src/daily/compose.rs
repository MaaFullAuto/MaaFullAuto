//! One-shot schedule patches and durable completion triggers.
use super::control::profile;
use super::definition::ordered_ids;
use super::model::{Occurrence, Phase};
use super::storage::{
    active_rows, change, commit, fresh_operation, get, live_rows, occurrence_change, op_change,
    rows,
};
use super::{api, fault, queue};
use crate::Result;
use crate::protocol::{ApiError, Code, Reply};
use chrono::DateTime;
use planner_core::config::workspace::{Documents, schedule_id};
use planner_core::config::{Schedule, Snapshot};
use planner_core::state::{FactChange, Operation, Status, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path;

use planner_core::config::{
    Queue,
    workspace::{Business as WorkspaceBusiness, Policy},
};
use planner_core::state::Fact;

const OVERRIDE: &str = "daily.override";
const FOLLOWUP: &str = "daily.followup";

fn remove(namespace: &str, key: &str, version: u64) -> FactChange {
    FactChange {
        namespace: namespace.into(),
        key: key.into(),
        expected: Some(version),
        value: None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OverrideRequest {
    schedule_id: String,
    profile: Option<String>,
    scheme: Option<String>,
    tasks: Option<Vec<String>>,
    policy: Option<Policy>,
    expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Override {
    schedule_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    queue: bool,
    scheme: Option<String>,
    tasks: Option<Vec<String>>,
    policy: Option<Policy>,
    expires_at: Option<i64>,
}

impl Override {
    fn id(&self) -> String {
        match (self.queue, self.profile.as_deref()) {
            (true, None) => format!("schedule:{}", self.schedule_id),
            (true, Some(profile)) => format!("schedule:{}:{profile}", self.schedule_id),
            (false, Some(profile)) => format!("profile:{profile}:{}", self.schedule_id),
            (false, None) => unreachable!("standalone override has a profile"),
        }
    }

    fn view(&self) -> Value {
        let mut view = json!(self);
        view["override_id"] = json!(self.id());
        view
    }

    fn compile(
        &self,
        documents: &Documents,
        config_path: &Path,
        profile: &str,
        original: &Schedule,
    ) -> Result<Schedule> {
        let scheme = self
            .scheme
            .as_deref()
            .or_else(|| scheme_name(original))
            .ok_or("override target has no account scheme")?;
        let tasks: Option<Vec<WorkspaceBusiness>> = self
            .tasks
            .as_ref()
            .map(|tasks| serde_json::from_value(json!(tasks)))
            .transpose()?;
        let mut schedule = documents.compile_scheme_override(
            config_path,
            profile,
            scheme,
            tasks.as_deref(),
            self.policy.as_ref(),
        )?;
        schedule.id.clone_from(&original.id);
        schedule.times.clone_from(&original.times);
        schedule.weekdays.clone_from(&original.weekdays);
        schedule.enabled = original.enabled;
        schedule.timetable = original.timetable.clone();
        if let Some(timer) = &mut schedule.timetable {
            timer.scheme = scheme.into();
        }
        Ok(schedule)
    }
}

fn scheme_name(schedule: &Schedule) -> Option<&str> {
    schedule
        .timetable
        .as_ref()
        .map(|timer| timer.scheme.as_str())
        .or_else(|| schedule.id.split_once("--").map(|(_, scheme)| scheme))
}

fn matches_schedule(schedule: &Schedule, id: &str, profile: Option<&str>) -> bool {
    profile.is_none_or(|profile| schedule.profiles.iter().any(|name| name == profile))
        && (schedule.id == id
            || schedule
                .timetable
                .as_ref()
                .is_some_and(|timer| timer.id == id)
            || profile.is_some_and(|profile| {
                schedule.id == schedule_id(profile, id) || scheme_name(schedule) == Some(id)
            }))
}

fn matches_queue(queue: &Queue, id: &str, profile: Option<&str>) -> bool {
    (queue.id == id || queue.template_id() == Some(id))
        && profile
            .is_none_or(|profile| queue.members.iter().any(|member| member.profile == profile))
}

enum Target<'a> {
    Standalone(&'a Schedule, &'a str),
    Queue(&'a Queue),
}

fn target<'a>(
    snapshot: &'a Snapshot,
    id: &str,
    profile: Option<&'a str>,
) -> std::result::Result<Target<'a>, ApiError> {
    let mut queues = snapshot
        .config
        .queues
        .iter()
        .filter(|queue| queue.enabled && matches_queue(queue, id, profile));
    if let Some(queue) = queues.clone().find(|queue| queue.id == id) {
        return Ok(Target::Queue(queue));
    }
    if let Some(queue) = queues.next() {
        if queues.next().is_some() {
            return Err(api(
                Code::InvalidRequest,
                "choose a timetable for this reusable queue",
            ));
        }
        return Ok(Target::Queue(queue));
    }
    if let Some(profile) = profile {
        let mut schedules =
            snapshot.config.schedules.iter().filter(|schedule| {
                schedule.enabled && matches_schedule(schedule, id, Some(profile))
            });
        if let Some(schedule) = schedules.clone().find(|schedule| {
            schedule.id == id
                || schedule
                    .timetable
                    .as_ref()
                    .is_some_and(|timer| timer.id == id)
        }) {
            return Ok(Target::Standalone(schedule, profile));
        }
        if let Some(schedule) = schedules.next()
            && schedules.next().is_none()
        {
            return Ok(Target::Standalone(schedule, profile));
        }
    }
    Err(api(
        Code::InvalidRequest,
        "choose an enabled schedule and specify its profile for standalone work",
    ))
}

fn override_facts(store: &Store) -> Result<Vec<(String, u64, Override)>> {
    store
        .facts(OVERRIDE)?
        .into_iter()
        .map(|(key, fact)| Ok((key, fact.version, serde_json::from_value(fact.value)?)))
        .collect()
}

pub(crate) fn set_override(
    store: &mut Store,
    snapshot: &Snapshot,
    config_path: &Path,
    params: Value,
    now: i64,
) -> Reply {
    let request: OverrideRequest = crate::protocol::parse(params)?;
    if request.scheme.is_none() && request.tasks.is_none() && request.policy.is_none() {
        return Err(api(Code::InvalidRequest, "provide scheme, tasks or policy"));
    }
    if request
        .expires_at
        .is_some_and(|at| at <= now || DateTime::from_timestamp(at, 0).is_none())
    {
        return Err(api(
            Code::InvalidRequest,
            "override expiry must be a future timestamp",
        ));
    }
    if let Some(name) = &request.profile {
        profile(snapshot, name)?;
    }
    let target = target(snapshot, &request.schedule_id, request.profile.as_deref())?;
    let item = Override {
        schedule_id: match target {
            Target::Standalone(schedule, _) => schedule.id.clone(),
            Target::Queue(queue) => queue.id.clone(),
        },
        profile: request.profile.clone(),
        queue: matches!(target, Target::Queue(_)),
        scheme: request.scheme,
        tasks: request.tasks,
        policy: request.policy,
        expires_at: request.expires_at,
    };
    let documents = Documents::decode(&snapshot.content)?;
    let invalid = |_| {
        api(
            Code::InvalidRequest,
            "invalid override scheme, tasks or policy",
        )
    };
    match target {
        Target::Standalone(schedule, name) => {
            item.compile(&documents, config_path, name, schedule)
                .map_err(invalid)?;
        }
        Target::Queue(queue) => {
            let mut count = 0;
            for member in &queue.members {
                if item
                    .profile
                    .as_ref()
                    .is_some_and(|name| name != &member.profile)
                    || profile(snapshot, &member.profile).is_err()
                {
                    continue;
                }
                let original = snapshot
                    .config
                    .schedules
                    .iter()
                    .find(|schedule| schedule.id == schedule_id(&member.profile, &member.schedule))
                    .ok_or_else(fault)?;
                item.compile(&documents, config_path, &member.profile, original)
                    .map_err(invalid)?;
                count += 1;
            }
            if count == 0 {
                return Err(api(
                    Code::InvalidRequest,
                    "schedule has no enabled target accounts",
                ));
            }
        }
    }
    let id = item.id();
    let fact = change(store, OVERRIDE, &id, json!(item)).map_err(|_| fault())?;
    store.commit_control(&[fact], &[], &[])?;
    Ok(item.view())
}

pub(crate) fn list_overrides(
    store: &Store,
    snapshot: Option<&Snapshot>,
    params: Value,
    now: i64,
) -> Reply {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Filter {
        profile: Option<String>,
        schedule_id: Option<String>,
    }
    let filter: Filter = crate::protocol::parse(params)?;
    let overrides: Vec<_> = override_facts(store)
        .map_err(|_| fault())?
        .into_iter()
        .filter(|(_, _, item)| {
            item.expires_at.is_none_or(|at| at > now)
                && filter
                    .profile
                    .as_ref()
                    .is_none_or(|name| item.profile.as_ref() == Some(name))
                && filter.schedule_id.as_ref().is_none_or(|id| {
                    id == &item.schedule_id
                        || snapshot.is_some_and(|snapshot| {
                            if item.queue {
                                snapshot.config.queues.iter().any(|queue| {
                                    queue.id == item.schedule_id
                                        && matches_queue(queue, id, item.profile.as_deref())
                                })
                            } else {
                                snapshot.config.schedules.iter().any(|schedule| {
                                    schedule.id == item.schedule_id
                                        && matches_schedule(schedule, id, item.profile.as_deref())
                                })
                            }
                        })
                })
        })
        .map(|(_, _, item)| item.view())
        .collect();
    Ok(json!({"overrides":overrides}))
}

pub(crate) fn clear_override(
    store: &mut Store,
    snapshot: Option<&Snapshot>,
    params: Value,
) -> Reply {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Clear {
        override_id: Option<String>,
        schedule_id: Option<String>,
        profile: Option<String>,
    }
    let request: Clear = crate::protocol::parse(params)?;
    let overrides = override_facts(store).map_err(|_| fault())?;
    let found = match (request.override_id, request.schedule_id, request.profile) {
        (Some(id), None, None) => overrides
            .into_iter()
            .find(|(key, _, item)| key == &id || item.id() == id),
        (None, Some(id), profile) => {
            let canonical = snapshot
                .and_then(|snapshot| target(snapshot, &id, profile.as_deref()).ok())
                .map(|target| match target {
                    Target::Standalone(schedule, _) => schedule.id.as_str(),
                    Target::Queue(queue) => queue.id.as_str(),
                });
            overrides.into_iter().find(|(_, _, item)| {
                (item.schedule_id == id || canonical == Some(item.schedule_id.as_str()))
                    && item.profile == profile
            })
        }
        _ => {
            return Err(api(
                Code::InvalidRequest,
                "supply override_id or schedule_id and optional profile",
            ));
        }
    };
    let (key, version, item) = found.ok_or_else(|| api(Code::NotFound, "override not found"))?;
    store.commit_control(&[remove(OVERRIDE, &key, version)], &[], &[])?;
    Ok(json!({"cleared":true,"override_id":item.id()}))
}

pub(super) struct Overrides<'a> {
    compiler: Option<OverrideCompiler<'a>>,
    pending: Vec<(String, u64, Override)>,
    consumed: BTreeSet<String>,
}

struct OverrideCompiler<'a> {
    documents: Documents,
    config_path: &'a Path,
    state_root: &'a Path,
}

impl<'a> Overrides<'a> {
    pub(super) fn load(
        store: &mut Store,
        snapshot: Option<&Snapshot>,
        paths: Option<(&'a Path, &'a Path)>,
        now: i64,
    ) -> Result<Self> {
        let (expired, pending): (Vec<_>, Vec<_>) = override_facts(store)?
            .into_iter()
            .partition(|(_, _, item)| item.expires_at.is_some_and(|at| at <= now));
        if !expired.is_empty() {
            let facts: Vec<_> = expired
                .into_iter()
                .map(|(key, version, _)| remove(OVERRIDE, &key, version))
                .collect();
            store.commit_control(&facts, &[], &[])?;
        }
        let compiler = snapshot
            .filter(|_| !pending.is_empty())
            .zip(paths)
            .map(|(snapshot, (config_path, state_root))| {
                Ok::<_, planner_core::Error>(OverrideCompiler {
                    documents: Documents::decode(&snapshot.content)?,
                    config_path,
                    state_root,
                })
            })
            .transpose()?;
        Ok(Self {
            compiler,
            pending,
            consumed: BTreeSet::new(),
        })
    }

    pub(super) fn apply(&mut self, row: &mut Occurrence) -> bool {
        let Some(compiler) = &self.compiler else {
            return false;
        };
        let (queue, schedule_id) = row
            .queue
            .as_ref()
            .map_or((false, row.schedule_id.as_str()), |member| {
                (true, member.schedule_id.as_str())
            });
        let Some((key, _, item)) = self
            .pending
            .iter()
            .filter(|(_, _, item)| {
                item.queue == queue
                    && item.schedule_id == schedule_id
                    && item
                        .profile
                        .as_ref()
                        .is_none_or(|name| name == &row.profile)
            })
            .max_by_key(|(_, _, item)| item.profile.is_some())
        else {
            return false;
        };
        let schedule = match item.compile(
            &compiler.documents,
            compiler.config_path,
            &row.profile,
            &row.definition.schedule,
        ) {
            Ok(schedule) => schedule,
            Err(error) => {
                crate::daemon_log::report(
                    compiler.state_root,
                    format_args!(
                        "cannot apply daily override {} to {}: {error}",
                        item.id(),
                        row.id
                    ),
                );
                return false;
            }
        };
        row.configured_ids = ordered_ids(&schedule);
        if let Some(member) = &mut row.queue
            && let Some(timer) = &schedule.timetable
        {
            member.scheme.clone_from(&timer.scheme);
        }
        row.definition.schedule = schedule;
        row.override_id = Some(item.id());
        self.consumed.insert(key.clone());
        true
    }

    pub(super) fn take_removals(&mut self) -> Vec<FactChange> {
        let mut facts = Vec::new();
        self.pending.retain(|(key, version, _)| {
            if self.consumed.remove(key) {
                facts.push(remove(OVERRIDE, key, *version));
                false
            } else {
                true
            }
        });
        facts
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowupCondition {
    #[default]
    AnyTerminal,
    Succeeded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AfterSpec {
    pub occurrence_id: Option<String>,
    pub batch_id: Option<String>,
    pub schedule_id: Option<String>,
    pub profile: Option<String>,
    #[serde(default)]
    pub condition: FollowupCondition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Bound {
    OccurrenceId(String),
    BatchId(String),
}

impl Bound {
    fn from_occurrence(row: &Occurrence) -> Self {
        match &row.queue {
            Some(member) => Self::BatchId(member.batch_id.clone()),
            None => Self::OccurrenceId(row.id.clone()),
        }
    }

    fn phases(&self, store: &Store) -> Result<Option<Vec<Phase>>> {
        match self {
            Self::OccurrenceId(id) => Ok(get(store, id)?.map(|row| vec![row.phase])),
            Self::BatchId(id) => {
                if let Some(operation) = store.get(id)?
                    && let Some(members) = operation
                        .result
                        .as_ref()
                        .and_then(|result| result["members"].as_array())
                {
                    let phases = members
                        .iter()
                        .map(|member| {
                            let id = member["occurrence_id"]
                                .as_str()
                                .ok_or("batch occurrence ID missing")?;
                            Ok(get(store, id)?.map(|row| row.phase))
                        })
                        .collect::<Result<Option<Vec<_>>>>()?;
                    return Ok(phases.filter(|phases| !phases.is_empty()));
                }
                let phases: Vec<_> = rows(store)?
                    .into_iter()
                    .filter(|row| {
                        row.queue
                            .as_ref()
                            .is_some_and(|member| member.batch_id == *id)
                    })
                    .map(|row| row.phase)
                    .collect();
                Ok((!phases.is_empty()).then_some(phases))
            }
        }
    }
}

impl AfterSpec {
    fn matching<'a>(&self, rows: &'a [Occurrence]) -> impl Iterator<Item = &'a Occurrence> {
        let id = self.schedule_id.clone().unwrap_or_default();
        let profile = self.profile.clone();
        rows.iter().filter(move |row| {
            profile.as_ref().is_none_or(|name| name == &row.profile)
                && (row.schedule_id == id
                    || matches_schedule(&row.definition.schedule, &id, profile.as_deref())
                    || row.queue.as_ref().is_some_and(|member| {
                        member.schedule_id == id || member.queue_id.as_deref() == Some(&id)
                    }))
        })
    }
}

fn creation_key(row: &Occurrence) -> (i64, i64, &str) {
    (
        row.created_at.unwrap_or(row.scheduled_at),
        row.scheduled_at,
        &row.id,
    )
}

fn bind_next(followup: &mut Followup, rows: &[Occurrence]) {
    followup.bound = followup
        .after
        .matching(rows)
        .filter(|row| creation_key(row).0 >= followup.armed_at)
        .min_by(|left, right| creation_key(left).cmp(&creation_key(right)))
        .map(Bound::from_occurrence);
}

pub(super) fn bind_admitted(
    store: &Store,
    rows: &[Occurrence],
    changes: &[FactChange],
) -> Result<Vec<FactChange>> {
    let mut bindings = Vec::new();
    if rows.is_empty() {
        return Ok(bindings);
    }
    for (id, fact) in store.facts(FOLLOWUP)? {
        if changes
            .iter()
            .any(|change| change.namespace == FOLLOWUP && change.key == id)
        {
            continue;
        }
        let mut followup: Followup = serde_json::from_value(fact.value)?;
        if followup.bound.is_none() {
            bind_next(&mut followup, rows);
            if followup.bound.is_some() {
                bindings.push(binding_change(&id, fact.version, &followup));
            }
        }
    }
    Ok(bindings)
}

fn binding_change(id: &str, version: u64, followup: &Followup) -> FactChange {
    FactChange {
        namespace: FOLLOWUP.into(),
        key: id.into(),
        expected: Some(version),
        value: Some(json!(followup)),
    }
}

pub(super) fn resolve_after(
    store: &Store,
    snapshot: &Snapshot,
    after: &AfterSpec,
) -> std::result::Result<Option<Bound>, ApiError> {
    let missing = || api(Code::NotFound, "follow-up prerequisite not found");
    let bound = match (&after.occurrence_id, &after.batch_id, &after.schedule_id) {
        (Some(id), None, None) => {
            get(store, id).map_err(|_| fault())?.ok_or_else(missing)?;
            Bound::OccurrenceId(id.clone())
        }
        (None, Some(id), None) => {
            let batch = Bound::BatchId(id.clone());
            if batch.phases(store).map_err(|_| fault())?.is_none() {
                return Err(missing());
            }
            batch
        }
        (None, None, Some(id)) => {
            let rows = active_rows(store).map_err(|_| fault())?;
            if let Some(row) = after
                .matching(&rows)
                .min_by(|left, right| creation_key(left).cmp(&creation_key(right)))
            {
                return Ok(Some(Bound::from_occurrence(row)));
            }
            let profile = after.profile.as_deref();
            if !snapshot
                .config
                .schedules
                .iter()
                .any(|schedule| matches_schedule(schedule, id, profile))
                && !snapshot
                    .config
                    .queues
                    .iter()
                    .any(|queue| matches_queue(queue, id, profile))
            {
                return Err(missing());
            }
            return Ok(None);
        }
        _ => {
            return Err(api(
                Code::InvalidRequest,
                "after requires exactly one of occurrence_id, batch_id or schedule_id",
            ));
        }
    };
    Ok(Some(bound))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Action {
    Daily(Box<Occurrence>),
    Schedule(queue::PreparedBatch),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Followup {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    after: AfterSpec,
    bound: Option<Bound>,
    armed_at: i64,
    expires_at: i64,
    action: Action,
}

impl Followup {
    fn view(&self, id: &str) -> Value {
        let (method, schedule_id) = match &self.action {
            Action::Daily(row) => ("daily.run", row.schedule_id.as_str()),
            Action::Schedule(batch) => ("schedule.run", batch.schedule_id.as_str()),
        };
        json!({"followup_id":id,"operation_id":id,"profile":self.profile,"after":self.after,"bound":self.bound,
            "armed_at":self.armed_at,"expires_at":self.expires_at,"method":method,"schedule_id":schedule_id})
    }
}

fn ack(id: &str, bound: Value) -> Value {
    json!({"operation_id":id,"followup_id":id,"accepted":true,"queued_after":true,"bound":bound})
}

pub(super) fn followup_ack(store: &Store, operation: &Operation) -> Reply {
    let bound = store
        .fact(FOLLOWUP, &operation.id)?
        .map(|fact| fact.value["bound"].clone())
        .or_else(|| {
            operation
                .result
                .as_ref()
                .map(|result| result["bound"].clone())
        })
        .unwrap_or_default();
    Ok(ack(&operation.id, bound))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn arm(
    store: &mut Store,
    snapshot: &Snapshot,
    id: String,
    params: Value,
    after: AfterSpec,
    bound: Option<Bound>,
    action: Action,
    now: i64,
) -> Reply {
    let (profile, expires_at, method) = match &action {
        Action::Daily(row) => (Some(row.profile.clone()), row.expires_at, "daily.run"),
        Action::Schedule(batch) => (None, batch.expires_at, "schedule.run"),
    };
    let followup = Followup {
        profile,
        after,
        bound,
        armed_at: now,
        expires_at,
        action,
    };
    let key = params["idempotency_key"]
        .as_str()
        .ok_or_else(fault)?
        .to_owned();
    let operation = fresh_operation(
        now,
        id.clone(),
        method,
        followup.profile.clone(),
        key,
        &snapshot.revision,
        params,
        Status::Queued,
        Some(followup.view(&id)),
    );
    let fact = change(store, FOLLOWUP, &id, json!(followup)).map_err(|_| fault())?;
    store.commit_control(&[fact], &[operation], &[])?;
    Ok(ack(&id, json!(followup.bound)))
}

pub(crate) fn list_followups(store: &Store, params: Value) -> Reply {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Filter {
        profile: Option<String>,
    }
    let filter: Filter = crate::protocol::parse(params)?;
    let mut views = Vec::new();
    for (id, fact) in store.facts(FOLLOWUP)? {
        let followup: Followup = serde_json::from_value(fact.value).map_err(|_| fault())?;
        if filter.profile.as_ref().is_none_or(|name| {
            followup.profile.as_ref() == Some(name)
                || matches!(&followup.action, Action::Schedule(batch) if batch.rows.iter().any(|row| row.profile == *name))
        }) {
            views.push(followup.view(&id));
        }
    }
    Ok(json!({"followups":views}))
}

pub(crate) fn cancel_followup(store: &mut Store, params: Value, now: i64) -> Reply {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Cancel {
        followup_id: Option<String>,
        operation_id: Option<String>,
    }
    let request: Cancel = crate::protocol::parse(params)?;
    let id = match (request.followup_id, request.operation_id) {
        (Some(id), None) | (None, Some(id)) => id,
        _ => {
            return Err(api(
                Code::InvalidRequest,
                "supply exactly one of followup_id or operation_id",
            ));
        }
    };
    if !cancel_operation(store, &id, now).map_err(|_| fault())? {
        return Err(api(Code::NotFound, "follow-up not found"));
    }
    Ok(json!({"cancelled":true,"followup_id":id,"operation_id":id}))
}

pub(crate) fn cancel_operation(store: &mut Store, id: &str, now: i64) -> Result<bool> {
    let Some(fact) = store.fact(FOLLOWUP, id)? else {
        return Ok(false);
    };
    let mut operation = op_change(
        store,
        now,
        id,
        Status::Cancelled,
        Some(json!({"triggered":false,"reason":"follow-up cancelled","bound":fact.value["bound"]})),
        None,
    )?;
    operation.operation.cancel_requested = true;
    store.commit_control(&[remove(FOLLOWUP, id, fact.version)], &[operation], &[])?;
    Ok(true)
}

fn activate_row(row: &mut Occurrence, now: i64) {
    row.due_at = row.due_at.max(now);
    row.scheduled_at = row.due_at;
    row.created_at = Some(now);
}

fn trigger(store: &mut Store, id: &str, version: u64, followup: Followup, now: i64) -> Result<()> {
    let child_id = format!("followup-run-{id}");
    let key = format!("followup:{}", crate::random_id());
    let parent = store.get(id)?.ok_or("follow-up operation missing")?;
    let mut params = parent.request.params;
    params
        .as_object_mut()
        .ok_or("invalid follow-up parameters")?
        .remove("after");
    params["idempotency_key"] = json!(key);
    let (mut facts, mut operations, events, mut result) = match followup.action {
        Action::Daily(mut row) => {
            activate_row(&mut row, now);
            row.id = format!("temporary-{child_id}");
            row.operation_id = Some(child_id.clone());
            let operation = fresh_operation(
                now,
                child_id.clone(),
                "daily.run",
                Some(row.profile.clone()),
                key,
                &row.revision,
                params,
                Status::Queued,
                Some(row.view()),
            );
            (
                vec![occurrence_change(store, &row)?],
                vec![operation],
                vec![],
                json!({"occurrence_id":row.id}),
            )
        }
        Action::Schedule(mut batch) => {
            batch.id.clone_from(&child_id);
            for row in &mut batch.rows {
                activate_row(row, now);
                row.queue
                    .as_mut()
                    .ok_or("follow-up batch member missing")?
                    .batch_id
                    .clone_from(&child_id);
            }
            let (facts, operations, result) =
                batch.admission(store, "schedule.run", key, params, now)?;
            (
                facts,
                operations,
                vec![("queue", result)],
                json!({"batch_id":child_id}),
            )
        }
    };
    facts.push(remove(FOLLOWUP, id, version));
    result["triggered"] = json!(true);
    result["triggered_operation_id"] = json!(child_id);
    result["bound"] = json!(followup.bound);
    operations.push(op_change(
        store,
        now,
        id,
        Status::Succeeded,
        Some(result),
        None,
    )?);
    commit(store, &facts, &operations, &events)
}

pub(super) fn advance_followups(store: &mut Store, now: i64) -> Result<()> {
    loop {
        let mut triggered = false;
        for (id, fact) in store.facts(FOLLOWUP)? {
            triggered |= advance_followup(store, &id, fact, now)?;
        }
        if !triggered {
            return Ok(());
        }
    }
}

fn advance_followup(store: &mut Store, id: &str, fact: Fact, now: i64) -> Result<bool> {
    let mut followup: Followup = serde_json::from_value(fact.value)?;
    if now >= followup.expires_at {
        let reason = "follow-up execution window expired";
        let result = json!({"triggered":false,"reason":reason,"bound":followup.bound});
        let operation = op_change(
            store,
            now,
            id,
            Status::Failed,
            Some(result),
            Some(reason.into()),
        )?;
        store.commit_control(&[remove(FOLLOWUP, id, fact.version)], &[operation], &[])?;
        return Ok(false);
    }
    let unbound = followup.bound.is_none();
    if unbound {
        bind_next(&mut followup, &live_rows(store)?);
    }
    let Some(bound) = &followup.bound else {
        return Ok(false);
    };
    if let Some(phases) = bound.phases(store)?
        && phases.iter().all(|phase| phase.terminal())
    {
        if followup.after.condition == FollowupCondition::Succeeded
            && phases.iter().any(|phase| *phase != Phase::Succeeded)
        {
            let result =
                json!({"triggered":false,"reason":"prerequisite did not succeed","bound":bound});
            let operation = op_change(store, now, id, Status::Cancelled, Some(result), None)?;
            store.commit_control(&[remove(FOLLOWUP, id, fact.version)], &[operation], &[])?;
            return Ok(false);
        }
        trigger(store, id, fact.version, followup, now)?;
        return Ok(true);
    }
    if unbound {
        store.commit_control(&[binding_change(id, fact.version, &followup)], &[], &[])?;
    }
    Ok(false)
}

pub(super) fn next_wake(store: &Store, now: i64) -> Result<Option<i64>> {
    Ok(store
        .facts(OVERRIDE)?
        .into_iter()
        .chain(store.facts(FOLLOWUP)?)
        .filter_map(|(_, fact)| fact.value["expires_at"].as_i64().filter(|at| *at > now))
        .min())
}
