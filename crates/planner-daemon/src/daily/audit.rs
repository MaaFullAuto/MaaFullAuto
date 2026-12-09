//! The roster belongs to the selected, frozen Core plan. Skland can reorder rooms of
//! the same type; an observed room may satisfy at most one planned room.
use super::MAINTENANCE_EXEMPTION;
use super::model::{BusinessReport, BusinessState, DailyRound, Occurrence, Phase};
use super::storage::{change, commit, get, occurrence_change, op_change};
use crate::Result;
use planner_core::state::{FactChange, Status, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use planner_planning::daily::{Attachment, DailyPlan};
use skland_api::CharacterInfo;

const FACILITIES: [(&str, &str, &str); 7] = [
    ("Control", "control", "control"),
    ("Mfg", "manufacture", "manufactures"),
    ("Trade", "trading", "tradings"),
    ("Power", "power", "powers"),
    ("Reception", "meeting", "meeting"),
    ("Office", "hire", "hire"),
    ("Dorm", "dormitory", "dormitories"),
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Room {
    index: usize,
    required: BTreeSet<String>,
    candidates: BTreeSet<String>,
    autofill: bool,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Roster(BTreeMap<String, Vec<Room>>);

impl Roster {
    pub fn from_plan(plan: &DailyPlan, id: &str) -> Option<Self> {
        let task = plan
            .tasks
            .iter()
            .find(|t| t.business_id == id && t.task_type == "Infrast")?;
        let parameter = |key: &str| {
            plan.core
                .get("Infrast", key)
                .or_else(|| task.params.get(key))
        };
        if parameter("mode")
            .is_some_and(|mode| mode.as_i64() != Some(planner_core::maa_task::CUSTOM_INFRAST_MODE))
        {
            return None;
        }
        let filename = parameter("filename")?.as_str()?.strip_prefix("@file:")?;
        let Attachment::Json(doc) = plan.attachments.get(filename)? else {
            return None;
        };
        let index = parameter("plan_index")?.as_u64()? as usize;
        let rooms = doc.get("plans")?.get(index)?.get("rooms")?.as_object()?;
        let enabled = parameter("facility").and_then(Value::as_array);
        let mut roster = BTreeMap::new();
        for (core, native, skland) in FACILITIES {
            if enabled.is_some_and(|list| !list.iter().any(|v| v == core)) {
                continue;
            }
            let Some(list) = rooms.get(native) else {
                continue;
            };
            for (index, room) in list.as_array()?.iter().enumerate() {
                if room.get("skip").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let names = |field: &str| -> Option<BTreeSet<String>> {
                    match room.get(field) {
                        None => Some(BTreeSet::new()),
                        Some(v) => v
                            .as_array()?
                            .iter()
                            .map(|n| n.as_str().map(str::to_owned))
                            .collect(),
                    }
                };
                let required = names("operators")?;
                let candidates = names("candidates")?;
                let autofill = room
                    .get("autofill")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                // Core can leave an unavailable group untouched. A group name itself
                // is never a required operator, and a room with no names has no fixed roster.
                if room["use_operator_groups"] == true
                    || required.is_empty() && candidates.is_empty()
                {
                    continue;
                }
                roster
                    .entry(skland.to_owned())
                    .or_insert_with(Vec::new)
                    .push(Room {
                        index: index + 1,
                        required,
                        candidates,
                        autofill,
                    });
            }
        }
        Some(Self(roster))
    }

    pub fn compare(&self, info: &CharacterInfo) -> Result<Vec<String>> {
        if self.0.is_empty() {
            return Ok(Vec::new());
        }
        let names = info.operator_names()?;
        let building = info.player_info["building"]
            .as_object()
            .ok_or("missing building data")?;
        let mut differences = Vec::new();
        for (facility, rooms) in &self.0 {
            let observed = building.get(facility).ok_or("missing facility data")?;
            let observed = match observed {
                Value::Array(list) => list.as_slice(),
                Value::Object(_) => std::slice::from_ref(observed),
                _ => return Err("invalid facility observation".into()),
            };
            let mut actual = Vec::new();
            for room in observed {
                let mut team = BTreeSet::new();
                for member in room["chars"]
                    .as_array()
                    .ok_or("missing facility operators")?
                {
                    let id = member["charId"]
                        .as_str()
                        .ok_or("invalid facility operator")?;
                    team.insert(names.get(id).ok_or("unknown facility operator")?.clone());
                }
                actual.push(team);
            }
            if actual.len() < rooms.len() {
                return Err(format!("incomplete facility observation: {facility}").into());
            }
            let mut assigned = vec![None; actual.len()];
            for i in 0..rooms.len() {
                assign(
                    i,
                    rooms,
                    &actual,
                    &mut assigned,
                    &mut vec![false; actual.len()],
                );
            }
            let matched: BTreeSet<_> = assigned.iter().flatten().copied().collect();
            let mut available: BTreeSet<_> = (0..actual.len())
                .filter(|i| assigned[*i].is_none())
                .collect();
            for (i, room) in rooms
                .iter()
                .enumerate()
                .filter(|(i, _)| !matched.contains(i))
            {
                let nearest = available
                    .iter()
                    .copied()
                    .min_by_key(|j| room.required.symmetric_difference(&actual[*j]).count());
                let seen = nearest
                    .map(|j| {
                        available.remove(&j);
                        actual[j].clone()
                    })
                    .unwrap_or_default();
                let missing = room.required.difference(&seen).cloned().collect::<Vec<_>>();
                let extra = seen
                    .iter()
                    .filter(|n| !room.required.contains(*n) && !room.candidates.contains(*n))
                    .cloned()
                    .collect::<Vec<_>>();
                differences.push(format!(
                    "{facility} #{} 缺少 [{}]，实际 [{}]，额外 [{}]",
                    rooms[i].index,
                    missing.join("、"),
                    seen.into_iter().collect::<Vec<_>>().join("、"),
                    extra.join("、")
                ));
            }
        }
        Ok(differences)
    }
}
fn assign(
    i: usize,
    expected: &[Room],
    actual: &[BTreeSet<String>],
    assigned: &mut [Option<usize>],
    seen: &mut [bool],
) -> bool {
    let plan = &expected[i];
    for (j, team) in actual.iter().enumerate() {
        if seen[j]
            || !plan.required.is_subset(team)
            || (!plan.autofill
                && !team
                    .difference(&plan.required)
                    .all(|name| plan.candidates.contains(name)))
        {
            continue;
        }
        seen[j] = true;
        if assigned[j].is_none_or(|old| assign(old, expected, actual, assigned, seen)) {
            assigned[j] = Some(i);
            return true;
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditStatus {
    Waiting,
    Matched,
    Unconfirmed,
    NoFixedRoster,
    Mismatch,
    Retrying,
    Exhausted,
    Superseded,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Audit {
    pub attempt: String,
    pub business: String,
    pub completed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_confirmed_ms: Option<u64>,
    pub next_at: i64,
    pub status: AuditStatus,
    pub store_ts: Option<i64>,
    #[serde(default)]
    pub mismatch_store_ts: Option<i64>,
    pub differences: Vec<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    pub expected: Roster,
    pub retries: u32,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resume {
    pub phase: Phase,
    pub reason: Option<String>,
    pub due_at: i64,
    pub round: DailyRound,
    pub selected: Vec<String>,
    pub scope: Option<Vec<planner_planning::daily::PreparationActivityScope>>,
    pub retries: u32,
}

const POLL_INTERVAL: i64 = 60;
const FAST_POLL_WINDOW: i64 = 10 * 60;
const SLOW_POLL_INTERVAL: i64 = 5 * 60;
const AUDIT_TIMEOUT: i64 = 60 * 60;
const MAX_REPAIRS: u32 = 3;

impl Audit {
    fn waiting(&self) -> bool {
        self.status == AuditStatus::Waiting
    }
    fn snapshot_not_before_ms(&self) -> u64 {
        self.room_confirmed_ms.unwrap_or(self.completed_ms)
    }
    pub(super) fn deadline(&self) -> i64 {
        self.completed_ms.div_ceil(1_000) as i64 + AUDIT_TIMEOUT
    }
    fn poll_interval(&self, now: i64) -> i64 {
        if now < self.completed_ms.div_ceil(1_000) as i64 + FAST_POLL_WINDOW {
            POLL_INTERVAL
        } else {
            SLOW_POLL_INTERVAL
        }
    }
    pub fn view(&self) -> Value {
        json!({"attempt_id":self.attempt,"business_id":self.business,"completed_at_ms":self.completed_ms,
             "snapshot_not_before_ms":self.snapshot_not_before_ms(),
             "status":self.status,"store_ts":self.store_ts,"mismatch_store_ts":self.mismatch_store_ts,"differences":self.differences,
             "fixed_rooms":self.expected.0.values().map(Vec::len).sum::<usize>(),"last_error":self.last_error,
             "retry_number":self.retries,"deadline_at":self.deadline(),
             "next_check_at":self.waiting().then_some(self.next_at).filter(|at| *at < self.deadline())})
    }
}

fn start(
    row: &mut Occurrence,
    attempt: &str,
    business: &str,
    completed_ms: u64,
    room_confirmed_ms: Option<u64>,
    expected: Roster,
    now: i64,
) {
    if completed_ms == 0
        || row
            .audit
            .as_ref()
            .is_some_and(|a| a.completed_ms >= completed_ms)
    {
        return;
    }
    let retries = row
        .repair_resume
        .as_ref()
        .and(row.audit.as_ref())
        .map_or(0, |a| a.retries);
    row.audit = Some(Audit {
        attempt: attempt.into(),
        business: business.into(),
        completed_ms,
        room_confirmed_ms: room_confirmed_ms.filter(|&ms| ms > 0 && ms <= completed_ms),
        next_at: now,
        status: if expected.0.is_empty() {
            AuditStatus::NoFixedRoster
        } else {
            AuditStatus::Waiting
        },
        store_ts: None,
        mismatch_store_ts: None,
        differences: vec![],
        last_error: None,
        expected,
        retries,
    });
}

pub(crate) fn completed(
    store: &mut Store,
    id: &str,
    attempt: &str,
    business: &str,
    completed_ms: u64,
    room_confirmed_ms: Option<u64>,
    now: i64,
) -> Result<()> {
    let Some(mut row) = get(store, id)? else {
        return Ok(());
    };
    if row.phase != Phase::Running || row.attempt_id.as_deref() != Some(attempt) {
        return Ok(());
    }
    let Some(roster) = row.prepared_rosters.get(business).cloned() else {
        return Ok(());
    };
    start(
        &mut row,
        attempt,
        business,
        completed_ms,
        room_confirmed_ms,
        roster,
        now,
    );
    save(store, &row, now, "infrast_completed")
}

pub(super) fn reconcile_report(
    row: &mut Occurrence,
    report: &BusinessReport,
    attempt: &str,
    now: i64,
) {
    if let Some(outcome) = &report.outcome {
        for b in &outcome.businesses {
            if let Some(roster) = row.prepared_rosters.get(&b.id).cloned() {
                if b.status == planner_execution::BusinessStatus::Succeeded {
                    if let Some(ms) = b.details["infrast_completed_ms"]
                        .as_u64()
                        .or_else(|| b.evidence.iter().map(|e| e.observed_at_ms).max())
                    {
                        start(
                            row,
                            attempt,
                            &b.id,
                            ms,
                            b.details["infrast_room_confirmed_ms"].as_u64(),
                            roster,
                            now,
                        );
                    }
                } else if row
                    .audit
                    .as_ref()
                    .is_some_and(|a| a.attempt == attempt && a.business == b.id)
                {
                    row.audit.as_mut().unwrap().status = AuditStatus::Superseded;
                }
            }
        }
    }
    row.prepared_rosters.clear();
}

fn save(store: &mut Store, row: &Occurrence, now: i64, event: &str) -> Result<()> {
    let mut ops = Vec::new();
    if let Some(id) = &row.operation_id {
        let status = match row.phase {
            Phase::Pending | Phase::RetryWaiting | Phase::AwaitingAudit => Status::Queued,
            Phase::Succeeded | Phase::Skipped => Status::Succeeded,
            Phase::Failed | Phase::Expired => Status::Failed,
            Phase::Cancelled => Status::Cancelled,
            _ => store.get(id)?.ok_or("parent not found")?.status,
        };
        ops.push(op_change(
            store,
            now,
            id,
            status,
            Some(row.view()),
            row.reason.clone(),
        )?);
    }
    let mut facts = vec![occurrence_change(store, row)?];
    facts.extend(generation_change(store, row)?);
    if let Some(receipt) = row.maintenance_exemption() {
        facts.push(change(store, MAINTENANCE_EXEMPTION, "latest", receipt)?);
    }
    commit(
        store,
        &facts,
        &ops,
        &[(
            "daily",
            json!({"kind":event,"occurrence_id":row.id,"profile":row.profile,"audit":row.audit.as_ref().map(Audit::view),"at":now}),
        )],
    )
}

fn restore(row: &mut Occurrence) {
    if let Some(resume) = row.repair_resume.take() {
        row.round = resume.round;
        row.selected_ids = resume.selected;
        row.retry_number = resume.retries;
        row.activity_scope = resume.scope;
        row.phase = resume.phase;
        row.reason = resume.reason;
        row.due_at = resume.due_at;
    }
}

fn transition(row: &mut Occurrence, now: i64) {
    if row.phase == Phase::AwaitingAudit {
        row.phase = row.after_audit.take().unwrap_or(Phase::Succeeded);
    }
    let Some(a) = row.audit.as_ref() else { return };
    if a.status == AuditStatus::Mismatch
        && row.repair_resume.is_none()
        && now < row.expires_at
        && matches!(
            row.phase,
            Phase::Pending
                | Phase::RetryWaiting
                | Phase::Succeeded
                | Phase::Skipped
                | Phase::Failed
        )
    {
        if a.retries >= MAX_REPAIRS {
            if let Some(b) = row.business.iter_mut().find(|b| b.id == a.business) {
                b.status = BusinessState::Failed;
                b.reason = Some("infrast_roster_mismatch".into());
                b.retryable = false;
            }
            row.audit.as_mut().unwrap().status = AuditStatus::Exhausted;
        } else {
            row.repair_resume = Some(Resume {
                round: row.round.clone(),
                selected: row.selected_ids.clone(),
                scope: row.activity_scope.take(),
                retries: row.retry_number,
                phase: row.phase,
                reason: row.reason.take(),
                due_at: row.due_at,
            });
            let a = row.audit.as_mut().unwrap();
            a.retries += 1;
            a.status = AuditStatus::Retrying;
            row.retry_number = a.retries;
            row.phase = Phase::RetryWaiting;
            row.round = DailyRound::Infrast { remaining: vec![] };
            row.selected_ids = vec![a.business.clone()];
            row.finished_at = None;
            row.due_at = now;
        }
    }
    if matches!(row.phase, Phase::Succeeded | Phase::Skipped | Phase::Failed) {
        match row.audit.as_ref().map(|a| a.status) {
            Some(AuditStatus::Waiting) => {
                row.after_audit = Some(row.phase);
                row.phase = Phase::AwaitingAudit;
                row.finished_at = None;
            }
            Some(AuditStatus::Exhausted) => {
                row.phase = Phase::Failed;
                row.reason = Some("infrast_roster_mismatch: repair attempts exhausted".into());
                row.finished_at = Some(now);
            }
            _ => {
                row.finished_at = Some(now);
            }
        }
    }
}

pub(super) fn after_round(row: &mut Occurrence, now: i64) {
    if row.repair_resume.is_some()
        && matches!(row.phase, Phase::Succeeded | Phase::Skipped | Phase::Failed)
    {
        let verified = row.audit.as_ref().is_some_and(|a| {
            row.attempt_id.as_deref() == Some(&a.attempt) && a.status != AuditStatus::Superseded
        });
        if !verified && let Some(a) = row.audit.as_mut() {
            a.status = AuditStatus::Mismatch;
        }
        restore(row);
    }
    transition(row, now);
}
pub(super) fn generation_change(store: &Store, row: &Occurrence) -> Result<Option<FactChange>> {
    let Some(a) = &row.audit else { return Ok(None) };
    let latest = store
        .fact("daily.audit_generation", &row.profile)?
        .and_then(|f| f.value.as_u64())
        .unwrap_or(0);
    if latest >= a.completed_ms {
        return Ok(None);
    }
    Ok(Some(change(
        store,
        "daily.audit_generation",
        &row.profile,
        json!(a.completed_ms),
    )?))
}
pub(crate) fn supersede(store: &mut Store, row: &mut Occurrence, now: i64) -> Result<bool> {
    let Some(a) = &row.audit else {
        return Ok(false);
    };
    if matches!(
        a.status,
        AuditStatus::Matched
            | AuditStatus::Unconfirmed
            | AuditStatus::NoFixedRoster
            | AuditStatus::Superseded
            | AuditStatus::Exhausted
    ) || !store
        .fact("daily.audit_generation", &row.profile)?
        .and_then(|f| f.value.as_u64())
        .is_some_and(|newer| newer > a.completed_ms)
    {
        return Ok(false);
    }
    row.audit.as_mut().unwrap().status = AuditStatus::Superseded;
    if !matches!(row.phase, Phase::Running | Phase::Preparing) {
        restore(row);
    }
    transition(row, now);
    save(store, row, now, "infrast_audit_superseded")?;
    Ok(true)
}

pub(crate) fn expire(store: &mut Store, row: &mut Occurrence, now: i64) -> Result<bool> {
    let Some(a) = row
        .audit
        .as_mut()
        .filter(|a| a.waiting() && now >= a.deadline())
    else {
        return Ok(false);
    };
    a.status = AuditStatus::Unconfirmed;
    transition(row, now);
    save(store, row, now, "infrast_audit_unconfirmed")?;
    let _ = store.append_log(&crate::logging::record(
        &format!("profile:{}", row.profile),
        "warning",
        "infrast_audit",
        &format!(
            "基建完成后 {} 分钟内未能从森空岛确认名单，保留本次 Core 执行结果。",
            AUDIT_TIMEOUT / 60
        ),
    ));
    Ok(true)
}

// Reserve the next time before starting I/O, including across daemon restarts.
pub(crate) fn claim(store: &mut Store, row: &mut Occurrence, now: i64) -> Result<bool> {
    let Some(a) = row
        .audit
        .as_mut()
        .filter(|a| a.waiting() && a.next_at <= now && now < a.deadline())
    else {
        return Ok(false);
    };
    let last = store
        .fact("daily.audit_clock", &row.profile)?
        .and_then(|f| f.value.as_i64());
    if let Some(at) = last
        .map(|n| n.saturating_add(POLL_INTERVAL))
        .filter(|at| *at > now)
    {
        a.next_at = at;
        commit(store, &[occurrence_change(store, row)?], &[], &[])?;
        return Ok(false);
    }
    a.next_at = now.saturating_add(a.poll_interval(now));
    commit(
        store,
        &[
            occurrence_change(store, row)?,
            change(store, "daily.audit_clock", &row.profile, json!(now))?,
        ],
        &[],
        &[],
    )?;
    Ok(true)
}
pub(crate) fn observed(
    store: &mut Store,
    id: &str,
    completed_ms: u64,
    info: std::result::Result<CharacterInfo, String>,
    now: i64,
) -> Result<()> {
    let Some(mut row) = get(store, id)? else {
        return Ok(());
    };
    if row.phase.terminal() {
        return Ok(());
    }
    if row
        .audit
        .as_ref()
        .is_none_or(|a| !a.waiting() || a.completed_ms != completed_ms)
    {
        return Ok(());
    }
    if supersede(store, &mut row, now)? || expire(store, &mut row, now)? {
        return Ok(());
    }
    let a = row.audit.as_mut().unwrap();
    let previous_error = a.last_error.take();
    let result = info.and_then(|info| {
        let ts = info.player_info["status"]["storeTs"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or("missing storeTs")?;
        if a.store_ts.is_some_and(|latest| ts < latest) {
            return Ok(None);
        }
        let differences = a.expected.compare(&info).map_err(|e| e.to_string())?;
        a.store_ts = Some(ts);
        if (ts as u64).saturating_mul(1_000) < a.snapshot_not_before_ms() {
            return Ok(None);
        }
        if differences.is_empty() {
            a.mismatch_store_ts = None;
            a.differences.clear();
            return Ok(Some(if a.expected.0.is_empty() {
                AuditStatus::NoFixedRoster
            } else {
                AuditStatus::Matched
            }));
        }
        if a.mismatch_store_ts.is_some_and(|first| ts > first) && a.differences == differences {
            return Ok(Some(AuditStatus::Mismatch));
        }
        a.mismatch_store_ts = Some(ts);
        a.differences = differences;
        Ok(None)
    });
    let event = match result {
        Ok(Some(status)) => {
            a.status = status;
            "infrast_audit_checked"
        }
        Ok(None) => "infrast_audit_waiting",
        Err(reason) => {
            a.last_error = Some(reason);
            "infrast_audit_unavailable"
        }
    };
    let confirmed = a.status == AuditStatus::Mismatch;
    let message = match a.status {
        AuditStatus::Matched => Some(("info", "森空岛换班后名单与本次排班一致。".to_owned())),
        AuditStatus::Waiting if a.last_error.is_some() && previous_error != a.last_error => {
            Some(("warning", "基建复核暂缺可靠数据，将继续查询。".to_owned()))
        }
        _ => None,
    };
    transition(&mut row, now);
    let message = if confirmed {
        let audit = row.audit.as_ref().unwrap();
        let next = match audit.status {
            AuditStatus::Retrying => format!("已安排第 {} 次补班", audit.retries),
            AuditStatus::Exhausted => "补班次数已耗尽".into(),
            _ if now >= row.expires_at => "补跑窗口已结束，保留 Core 结果".into(),
            _ if row.can_yield_to_base_repair() => "等待执行检查点后安排补班".into(),
            _ => "等待当前轮次结束后安排补班".into(),
        };
        Some((
            "warning",
            format!("森空岛名单不符 · {next} · {}", audit.differences.join("；")),
        ))
    } else {
        message
    };
    save(store, &row, now, event)?;
    if let Some((level, message)) = message {
        let _ = store.append_log(&crate::logging::record(
            &format!("profile:{}", row.profile),
            level,
            "infrast_audit",
            &message,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daily::{Business, definition::new_occurrence, next_wake};
    use std::path::Path;

    fn names(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|v| v.to_string()).collect()
    }
    fn room(index: usize, names_in: &[&str]) -> Room {
        Room {
            index,
            required: names(names_in),
            candidates: BTreeSet::new(),
            autofill: false,
        }
    }
    fn roster() -> Roster {
        Roster(BTreeMap::from([(
            "powers".into(),
            vec![room(1, &["甲"]), room(2, &["乙"])],
        )]))
    }
    fn observation(ts: i64, rooms: &[&[&str]]) -> CharacterInfo {
        let teams:Vec<_>=rooms.iter().map(|members|json!({"chars":members.iter().map(|id|json!({"charId":id})).collect::<Vec<_>>()})).collect();
        CharacterInfo {
            name: "fixture".into(),
            uid: "fixture".into(),
            cultivate: Value::Null,
            player_info: json!({"status":{"storeTs":ts},"charInfoMap":{"a":{"id":"a","name":"甲"},"b":{"id":"b","name":"乙"},"c":{"id":"c","name":"丙"}},"building":{"powers":teams}}),
        }
    }
    fn occurrence(profile: &str) -> Occurrence {
        let documents = planner_core::config::workspace::Documents {
            daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
            accounts: [(profile.to_owned(), format!("name='{profile}'\n[infrast]\nfile='base.json'\n[[schemes]]\nid='daily'\ntasks=['infrast','rewards']\n"))].into(),
        };
        let schedule = documents
            .compile(Path::new("config.toml"))
            .unwrap()
            .schedules
            .remove(0);
        let mut row = new_occurrence(&schedule, profile, "fixture", 10, 10000);
        row.attempt_id = Some("base".into());
        start(&mut row, "base", "task:0", 20_900, None, roster(), 21);
        row
    }
    #[test]
    fn matches_reordered_rooms_without_reusing_candidates_and_reports_actual_operators() {
        let mut plan = roster();
        assert!(
            plan.compare(&observation(21, &[&["b"], &["a"]]))
                .unwrap()
                .is_empty()
        );
        let diff = plan.compare(&observation(21, &[&["a"], &["c"]])).unwrap();
        assert_eq!(diff.len(), 1);
        assert!(diff[0].contains("缺少 [乙]") && diff[0].contains("额外 [丙]"));
        let r = plan.0.get_mut("powers").unwrap();
        r[0].candidates = names(&["丙"]);
        r[1].autofill = true;
        assert!(
            plan.compare(&observation(21, &[&["b", "c"], &["a", "c"]]))
                .unwrap()
                .is_empty()
        );
        assert!(
            plan.compare(&observation(21, &[&["a"], &["bad_id"]]))
                .is_err()
        );
    }
    fn poll(
        store: &mut Store,
        row: &Occurrence,
        at: i64,
        info: std::result::Result<CharacterInfo, String>,
    ) -> Occurrence {
        let mut current = get(store, &row.id).unwrap().unwrap();
        assert!(claim(store, &mut current, at).unwrap());
        let completed = current.audit.as_ref().unwrap().completed_ms;
        observed(store, &row.id, completed, info, at + 1).unwrap();
        get(store, &row.id).unwrap().unwrap()
    }

    #[test]
    fn matching_snapshot_after_last_room_passes_even_before_chain_end() {
        // beta: last dorm confirmed 23:48:52.011, chain completed 23:50:14.215.
        let completed_ms = 1_796_226_614_215;
        let room_confirmed_ms = 1_796_226_532_011;
        let first_poll = 1_796_226_615;
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = occurrence("one");
        start(
            &mut row,
            "shift",
            "task:0",
            completed_ms,
            Some(room_confirmed_ms),
            roster(),
            first_poll,
        );
        row.phase = Phase::Succeeded;
        row.expires_at = first_poll + 3600;
        after_round(&mut row, first_poll);
        save(&mut store, &row, first_poll, "test").unwrap();
        assert_eq!(
            row.view()["infrast_audit"]["snapshot_not_before_ms"],
            room_confirmed_ms
        );

        row = poll(
            &mut store,
            &row,
            first_poll,
            Ok(observation(1_796_226_532, &[&["b"], &["a"]])),
        );
        assert_eq!(row.phase, Phase::AwaitingAudit);

        let row = poll(
            &mut store,
            &row,
            first_poll + 60,
            Ok(observation(1_796_226_583, &[&["b"], &["a"]])),
        );
        assert_eq!(row.phase, Phase::Succeeded);
        assert_eq!(row.audit.as_ref().unwrap().status, AuditStatus::Matched);
    }

    #[test]
    fn missing_room_confirmation_uses_chain_end_for_matching_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = occurrence("one");
        save(&mut store, &row, 21, "test").unwrap();
        row = poll(&mut store, &row, 21, Ok(observation(20, &[&["a"], &["b"]])));
        assert_eq!(row.audit.as_ref().unwrap().status, AuditStatus::Waiting);
        row = poll(&mut store, &row, 81, Ok(observation(21, &[&["a"], &["b"]])));
        assert_eq!(row.audit.unwrap().status, AuditStatus::Matched);
    }

    #[test]
    fn requires_two_newer_snapshots_with_the_same_post_shift_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = occurrence("one");
        start(
            &mut row,
            "base",
            "task:0",
            30_900,
            Some(20_900),
            roster(),
            31,
        );
        save(&mut store, &row, 31, "test").unwrap();
        let missing_second = |ts| Ok(observation(ts, &[&["a"], &["c"]]));
        let missing_first = |ts| Ok(observation(ts, &[&["b"], &["c"]]));
        for (i, sample) in [
            missing_second(20),
            missing_second(20),
            missing_second(20),
            missing_second(21),
            missing_second(21),
            missing_first(22),
            missing_second(21),
            Err("offline".into()),
            missing_first(22),
            Ok(observation(23, &[])),
        ]
        .into_iter()
        .enumerate()
        {
            row = poll(&mut store, &row, 31 + i as i64 * POLL_INTERVAL, sample);
            assert_eq!(row.audit.as_ref().unwrap().status, AuditStatus::Waiting);
        }
        let row = poll(&mut store, &row, 631, missing_first(23));
        assert_eq!(row.audit.unwrap().status, AuditStatus::Retrying);
    }

    #[test]
    fn audit_slows_polls_after_ten_minutes_and_preserves_cadence_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = occurrence("one");
        save(&mut store, &row, 21, "test").unwrap();
        assert!(claim(&mut store, &mut row, 21).unwrap());
        assert_eq!(row.view()["infrast_audit"]["next_check_at"], 81);
        assert!(claim(&mut store, &mut row, 561).unwrap());
        assert_eq!(row.view()["infrast_audit"]["next_check_at"], 621);
        assert!(claim(&mut store, &mut row, 621).unwrap());
        drop(store);
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = get(&store, &row.id).unwrap().unwrap();
        assert_eq!(row.view()["infrast_audit"]["next_check_at"], 921);
        assert!(!claim(&mut store, &mut row, 920).unwrap());
        assert!(claim(&mut store, &mut row, 921).unwrap());
    }

    #[test]
    fn audit_timeout_preserves_core_success_and_ignores_late_results() {
        for timeout_before_response in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let mut row = occurrence("one");
            row.phase = Phase::Succeeded;
            after_round(&mut row, 21);
            save(&mut store, &row, 21, "test").unwrap();
            assert_eq!(row.phase, Phase::AwaitingAudit);
            let deadline = 3_621;
            assert!(claim(&mut store, &mut row, deadline - 300).unwrap());
            assert_eq!(
                next_wake(&store, None, deadline - 300).unwrap(),
                Some(deadline)
            );
            assert!(!expire(&mut store, &mut row, deadline - 1).unwrap());
            assert!(!claim(&mut store, &mut row, deadline).unwrap());
            if timeout_before_response {
                assert!(expire(&mut store, &mut row, deadline).unwrap());
            }
            observed(
                &mut store,
                &row.id,
                20_900,
                Ok(observation(deadline - 1, &[&["b"], &["a"]])),
                deadline,
            )
            .unwrap();
            let row = get(&store, &row.id).unwrap().unwrap();
            assert_eq!(row.phase, Phase::Succeeded);
            assert_eq!(row.view()["infrast_audit"]["status"], "unconfirmed");
            assert!(row.repair_resume.is_none());
        }
    }

    #[test]
    fn mismatch_confirmed_after_repair_window_only_records_audit_result() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = occurrence("one");
        row.phase = Phase::Succeeded;
        row.expires_at = 84;
        let completed = Business {
            id: "task:0".into(),
            status: BusinessState::Completed,
            evidence: vec!["core_completed".into()],
            retryable: false,
            reason: None,
        };
        row.business.push(completed.clone());
        after_round(&mut row, 21);
        save(&mut store, &row, 21, "test").unwrap();
        row = poll(&mut store, &row, 23, Ok(observation(22, &[&["a"], &["c"]])));
        row = poll(&mut store, &row, 83, Ok(observation(24, &[&["a"], &["c"]])));
        let audit = row.audit.unwrap();
        assert_eq!(audit.status, AuditStatus::Mismatch);
        assert_eq!(audit.differences.len(), 1);
        assert_eq!(audit.retries, 0);
        assert_eq!(row.phase, Phase::Succeeded);
        assert_eq!(row.business, [completed]);
        assert!(row.repair_resume.is_none());
        let logs = store.logs(0, 20, Some("profile:one")).unwrap();
        assert!(
            logs.entries
                .iter()
                .any(|entry| entry.record.message.contains("补跑窗口已结束"))
        );
    }

    #[test]
    fn stable_mismatch_schedules_one_repair_and_the_repair_starts_a_new_streak() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = occurrence("one");
        row.round = DailyRound::Remaining;
        row.selected_ids = vec!["task:1".into()];
        row.retry_number = 2;
        save(&mut store, &row, 21, "test").unwrap();
        row = poll(&mut store, &row, 23, Ok(observation(22, &[&["a"], &["c"]])));
        assert_eq!(row.selected_ids, ["task:1"]);
        assert!(row.repair_resume.is_none());
        drop(store);
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = get(&store, &row.id).unwrap().unwrap();
        assert!(!claim(&mut store, &mut row, 82).unwrap());
        row = poll(&mut store, &row, 83, Ok(observation(24, &[&["a"], &["c"]])));
        assert_eq!(row.selected_ids, ["task:0"]);
        assert_eq!(row.retry_number, 1);
        assert!(row.prioritizes_infrast(144).unwrap());
        let logs = store.logs(0, 20, Some("profile:one")).unwrap();
        assert!(
            logs.entries
                .iter()
                .any(|entry| entry.record.message.contains("已安排第 1 次补班"))
        );
        row.attempt_id = Some("repair".into());
        start(&mut row, "repair", "task:0", 180_700, None, roster(), 181);
        assert_eq!(row.audit.as_ref().unwrap().mismatch_store_ts, None);
        assert_eq!(row.audit.as_ref().unwrap().store_ts, None);
        row.phase = Phase::Succeeded;
        after_round(&mut row, 181);
        assert_eq!(row.round, DailyRound::Remaining);
        assert_eq!(row.selected_ids, ["task:1"]);
        assert_eq!(row.retry_number, 2);
        assert_eq!(row.audit.as_ref().unwrap().retries, 1);
        assert_eq!(row.phase, Phase::Pending);
    }
    #[test]
    fn repeated_unverified_repair_stops_after_three_and_preserves_other_work() {
        let mut row = occurrence("one");
        row.round = DailyRound::Remaining;
        row.phase = Phase::Pending;
        row.selected_ids = vec!["task:1".into()];
        row.audit.as_mut().unwrap().status = AuditStatus::Mismatch;
        transition(&mut row, 27);
        for i in 1..=3 {
            assert_eq!(row.phase, Phase::RetryWaiting);
            assert_eq!(row.audit.as_ref().unwrap().retries, i);
            row.attempt_id = Some(format!("repair-{i}"));
            row.phase = Phase::Failed;
            after_round(&mut row, 28);
        }
        assert_eq!(row.audit.as_ref().unwrap().status, AuditStatus::Exhausted);
        assert_eq!(row.phase, Phase::Pending);
        assert_eq!(row.selected_ids, ["task:1"]);
        row.phase = Phase::Succeeded;
        after_round(&mut row, 31);
        assert_eq!(row.phase, Phase::Failed);
    }
    #[test]
    fn base_repair_waits_for_exclusive_and_single_round_schemes_to_finish() {
        let mut row = occurrence("one");
        row.round = DailyRound::Remaining;
        row.definition.schedule.timetable =
            serde_json::from_value(json!({"id":"morning","emulator":"MuMu","scheme":"daily"}))
                .unwrap();
        assert!(!row.can_yield_to_base_repair());
        for rounds in [1, 2] {
            row.queue = serde_json::from_value(
                json!({"queue_id":"rotation","batch_id":"batch","position":0,"schedule_id":"morning","scheme":"daily","rounds":rounds}),
            )
            .unwrap();
            assert_eq!(row.can_yield_to_base_repair(), rounds == 2);
        }
    }
    #[test]
    fn running_work_only_yields_after_exit_and_prior_generation_cannot_schedule_repair() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let mut row = occurrence("one");
        row.phase = Phase::Running;
        row.round = DailyRound::Remaining;
        save(&mut store, &row, 21, "test").unwrap();
        for (at, ts) in [(23, 22), (83, 24)] {
            row = poll(&mut store, &row, at, Ok(observation(ts, &[&["c"], &["a"]])));
        }
        assert_eq!(row.audit.as_ref().unwrap().status, AuditStatus::Mismatch);
        assert_eq!(row.phase, Phase::Running);
        assert!(row.repair_resume.is_none());
        row.phase = Phase::Pending;
        row.selected_ids = vec!["task:1".into()];
        after_round(&mut row, 145);
        save(&mut store, &row, 145, "test").unwrap();
        let mut newer = occurrence("one");
        newer.id = "new-base".into();
        start(
            &mut newer,
            "new-base",
            "task:0",
            150_000,
            None,
            roster(),
            151,
        );
        save(&mut store, &newer, 151, "test").unwrap();
        assert!(supersede(&mut store, &mut row, 152).unwrap());
        assert_eq!(row.selected_ids, ["task:1"]);
        assert!(row.repair_resume.is_none());
        assert_eq!(row.audit.unwrap().status, AuditStatus::Superseded);
    }
}
