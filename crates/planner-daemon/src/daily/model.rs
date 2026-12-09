//! Persisted daily occurrences, attempt evidence and preparation facts.
use super::timetable::applicable;
use super::{audit, queue};
use crate::Result;
use chrono::{DateTime, Timelike};
use planner_core::config::{Schedule, Snapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Pending,
    Preparing,
    Running,
    RetryWaiting,
    AwaitingAudit,
    Succeeded,
    Failed,
    Skipped,
    Expired,
    Cancelled,
    NotRunning,
    RecoveryRequired,
}
impl Phase {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded
                | Self::Failed
                | Self::Skipped
                | Self::Expired
                | Self::Cancelled
                | Self::NotRunning
        )
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Periodic,
    Temporary,
    ManualRetry,
}
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DailyRound {
    #[default]
    Full,
    Infrast {
        remaining: Vec<String>,
    },
    Remaining,
}
impl DailyRound {
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Infrast { .. } => "infrast",
            Self::Remaining => "remaining",
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrozenFile {
    pub original: PathBuf,
    pub path: PathBuf,
    pub sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Definition {
    #[serde(default)]
    pub profile: Option<planner_core::config::Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_id: Option<String>,
    pub schedule: Schedule,
    pub files: Vec<FrozenFile>,
    pub frozen: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusinessState {
    Completed,
    Skipped,
    Failed,
    Pending,
    Unknown,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Business {
    pub id: String,
    pub status: BusinessState,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub retryable: bool,
    #[serde(default)]
    pub reason: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BusinessReport {
    pub tasks: Vec<Business>,
    pub cancelled: bool,
    pub recovery_required: bool,
    #[serde(default)]
    pub orundum: Option<AppliedProduction>,
    #[serde(default)]
    pub outcome: Option<planner_execution::ExecutionOutcome>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppliedProduction {
    pub intent_id: String,
    pub business_id: String,
    pub attempt_id: String,
    pub applied_at: i64,
    pub mode: String,
    pub evidence: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Occurrence {
    pub id: String,
    pub schedule_id: String,
    pub profile: String,
    pub revision: String,
    pub source: Source,
    pub scheduled_at: i64,
    pub due_at: i64,
    pub expires_at: i64,
    pub state_version: u64,
    pub phase: Phase,
    #[serde(default)]
    pub preemptible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_order: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yielded_to_schedule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_id: Option<String>,
    #[serde(default)]
    pub round: DailyRound,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<queue::Membership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audit: Option<audit::Audit>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub prepared_rosters: BTreeMap<String, audit::Roster>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commerce_resume: BTreeMap<String, planner_execution::request::CommerceResume>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cleared_this_run: BTreeMap<String, BTreeSet<planner_planning::catalog::StageKey>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair_resume: Option<audit::Resume>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_audit: Option<Phase>,
    pub definition: Definition,
    pub operation_id: Option<String>,
    pub attempt_id: Option<String>,
    pub retry_number: u32,
    pub selected_ids: Vec<String>,
    #[serde(default)]
    pub configured_ids: Vec<String>,
    #[serde(default)]
    pub business_manifest: Vec<planner_planning::daily::AdmittedBusiness>,
    #[serde(default)]
    pub activity_scope: Option<Vec<planner_planning::daily::PreparationActivityScope>>,
    #[serde(default)]
    pub diagnostics: Vec<planner_planning::daily::PreparationDiagnostic>,
    pub business: Vec<Business>,
    pub reason: Option<String>,
    pub retry_of: Option<String>,
    pub created_at: Option<i64>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub attempts: Vec<Attempt>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attempt {
    pub id: String,
    pub number: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub status: Phase,
    pub task_ids: Vec<String>,
    pub business_results: Vec<Business>,
    pub reason: Option<String>,
    pub report_digest: Option<String>,
}
impl Occurrence {
    pub(crate) fn shared_binding_current(&self, snapshot: &Snapshot) -> bool {
        let frozen = self.definition.profile.as_ref();
        let device = planner_runtime::mumu::name_key(
            frozen.map_or(self.profile.as_str(), |p| p.emulator_name()),
        );
        if self.shared() != snapshot.config.shared_emulator(&device) {
            return false;
        }
        if !self.shared() && self.definition.schedule.timetable.is_none() {
            return true;
        }
        snapshot.config.emulator_accounts(&device).any(|p| {
            p.enabled
                && p.name == self.profile
                && (!self.shared()
                    || frozen.is_some_and(|old| p.character_name == old.character_name))
        })
    }
    // A due timetable admission keeps its selected scheme across unrelated edits. An explicit
    // postponement still belongs to its original revision until it starts.
    pub(super) fn admitted_timetable(&self) -> bool {
        self.definition.schedule.timetable.is_some()
            && self.created_at.is_some()
            && (self.due_at == self.scheduled_at || !self.attempts.is_empty())
    }
    pub(super) fn shared(&self) -> bool {
        self.definition
            .profile
            .as_ref()
            .is_some_and(|p| !p.emulator_peers.is_empty())
    }
    pub(super) fn infrast_ids(&self) -> BTreeSet<String> {
        self.definition
            .schedule
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| task.task_type == "Infrast")
            .map(|(index, _)| format!("task:{index}"))
            .collect()
    }
    pub(crate) fn prioritizes_infrast(&self, now: i64) -> Result<bool> {
        if self.repair_resume.is_some() {
            return Ok(true);
        }
        if !self.queue.as_ref().map_or_else(
            || self.shared() && self.definition.schedule.timetable.is_none(),
            |q| q.rounds == 2,
        ) || self.round == DailyRound::Remaining
        {
            return Ok(false);
        }
        let base = self.infrast_ids();
        Ok(applicable(self, now)?.iter().any(|id| base.contains(id)))
    }
    pub(crate) fn can_yield_to_base_repair(&self) -> bool {
        !matches!(self.round, DailyRound::Infrast { .. })
            && (self.definition.schedule.timetable.is_none()
                || self.queue.as_ref().is_some_and(|q| q.rounds == 2))
    }
    pub(super) fn maintenance_exemption(&self) -> Option<Value> {
        if self.phase != Phase::Succeeded || self.source == Source::ManualRetry {
            return None;
        }
        let finished_at = self.finished_at?;
        let local =
            DateTime::from_timestamp(finished_at, 0)?.with_timezone(&chrono_tz::Asia::Shanghai);
        (6..12).contains(&local.hour()).then(|| {
            json!({
                "day":local.date_naive(), "profile":self.profile, "occurrence_id":self.id,
                "attempt_id":self.attempt_id, "finished_at":finished_at
            })
        })
    }
    pub fn view(&self) -> Value {
        let mut view = json!({"occurrence_id":self.id,"schedule_id":self.schedule_id,"profile":self.profile,"revision":self.revision,"source":self.source,"scheduled_at":self.scheduled_at,"due_at":self.due_at,"expires_at":self.expires_at,"state_version":self.state_version,"status":self.phase,"round":self.round.name(),"queue":self.queue,"operation_id":self.operation_id,"infrast_audit":self.audit.as_ref().map(audit::Audit::view),"attempt_id":self.attempt_id,"retry_number":self.retry_number,"task_ids":self.selected_ids,"configured_ids":self.configured_ids,"business_manifest":self.business_manifest,"activity_scope":self.activity_scope,"diagnostics":self.diagnostics,"business_results":self.business,"reason":self.reason,"retry_of":self.retry_of,"created_at":self.created_at,"started_at":self.started_at,"finished_at":self.finished_at,"attempts":self.attempts,"preemptible":self.preemptible,"queue_order":self.queue_order});
        if let Some(label) = &self.yielded_to_schedule {
            view["yielded_to_schedule"] = json!(label);
        }
        if let Some(id) = &self.override_id {
            view["override_id"] = json!(id);
        }
        view
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyRequest {
    pub occurrence: Occurrence,
    pub attempt_id: String,
    pub manual_entry: Option<String>,
    pub observation_after: Option<i64>,
    #[serde(default)]
    pub facts: PreparationFacts,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PreparationFacts {
    #[serde(default)]
    pub credit_fight_days: BTreeSet<String>,
    #[serde(default)]
    pub last_friend_visit_day: Option<String>,
    /// Verified ordinary, story and raid execution facts. Production merges fresh
    /// Skland observations in memory before planning.
    pub completed: BTreeMap<String, BTreeSet<planner_planning::catalog::StageKey>>,
    #[serde(default)]
    pub reopen_runs: Vec<planner_planning::progress::ReopenCompletion>,
    pub shop_proofs: BTreeMap<String, planner_planning::shop::ShopProof>,
    pub navigation_status: BTreeMap<String, planner_planning::shop::NavigationStatus>,
    pub navigation_bindings: BTreeMap<String, NavigationFact>,
    pub claim_rois: BTreeMap<String, [u32; 4]>,
    #[serde(default)]
    pub sss_cleared: BTreeMap<String, BTreeSet<(String, bool)>>,
    #[serde(default)]
    pub sss_proxy_shortage_day: Option<String>,
}
impl PreparationFacts {
    pub fn apply_daily_mall_limits(
        &self,
        day: &str,
        tasks: &mut [planner_planning::daily::CoreTask],
    ) {
        for (field, mut used, core_default) in [
            ("credit_fight", self.credit_fight_days.contains(day), false),
            (
                "visit_friends",
                self.last_friend_visit_day.as_deref() == Some(day),
                true,
            ),
        ] {
            for task in tasks.iter_mut().filter(|task| task.task_type == "Mall") {
                if task
                    .params
                    .get(field)
                    .and_then(Value::as_bool)
                    .unwrap_or(core_default)
                {
                    if used {
                        task.params.insert(field.into(), false.into());
                    }
                    used = true;
                }
            }
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NavigationFact {
    pub fingerprint: String,
    pub navigation_revision: String,
    pub status: planner_planning::shop::NavigationStatus,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    Preparation,
    NotRunning,
    Expired,
    Unavailable,
    Cancelled,
    RecoveryRequired,
}
#[derive(Debug, Clone)]
pub struct DailyFailure {
    pub kind: FailureKind,
}
impl std::fmt::Display for DailyFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "daily preparation {:?}", self.kind)
    }
}
impl std::error::Error for DailyFailure {}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Intent {
    pub intent_id: String,
    pub profile: String,
    pub status: String,
    pub requested_at: i64,
    pub attempt_id: Option<String>,
    pub business_id: Option<String>,
    pub applied_at: Option<i64>,
    pub evidence: Vec<String>,
}
