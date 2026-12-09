//! Worker-local adaptation and evidence. No SQLite, config writes, account access,
//! emulator lifecycle, or replay of an interrupted action is owned by this crate.
pub mod clearance;
mod closedown;
pub mod driver;
pub mod engine;
pub mod evidence;
mod farming;
pub mod intent;
pub mod png;
pub mod probe;
pub mod processing;
pub mod raid;
pub mod reopen_search;
pub mod report;
pub mod request;
pub mod rescue;
pub mod resources;
pub mod reward;
pub mod runner;
pub mod shop;
mod sss;
mod stronghold;
pub mod worker;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid execution input: {0}")]
    Invalid(String),
    #[error("runtime: {0}")]
    Runtime(#[from] planner_runtime::Error),
    #[error("planning: {0}")]
    Planning(#[from] planner_planning::Error),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("image: {0}")]
    Image(#[from] image::ImageError),
}
pub type Result<T> = std::result::Result<T, Error>;
pub(crate) fn invalid(s: impl Into<String>) -> Error {
    Error::Invalid(s.into())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusinessStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Unknown,
    Skipped,
    Cancelled,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub log: String,
    pub line: u64,
    pub observed_at_ms: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BusinessResult {
    pub id: String,
    pub status: BusinessStatus,
    pub reason: String,
    pub task_ids: Vec<i32>,
    pub evidence: Vec<EvidenceRef>,
    pub details: Value,
}
impl BusinessResult {
    pub fn infrast_plan_rejected(&self) -> bool {
        self.status == BusinessStatus::Skipped && self.details["infrast_plan_rejected"] == true
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Finished,
    Yielded,
    Failed,
    Cancelled,
    TimedOut,
    Disconnected,
    RecoveryRequired,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LedgerEvent {
    CreditFightCompleted {
        observed_at_ms: u64,
        evidence: Vec<EvidenceRef>,
    },
    FriendVisitCompleted {
        observed_at_ms: u64,
        evidence: Vec<EvidenceRef>,
    },
    LoginSucceeded {
        business_id: String,
        started_at_ms: u64,
        observed_at_ms: u64,
        evidence: Vec<EvidenceRef>,
    },
    StageCleared {
        activity_id: String,
        stage_id: String,
        is_raid: bool,
        script_id: u64,
        evidence: Vec<EvidenceRef>,
    },
    ReopenStageCompleted {
        activity_id: String,
        stage_id: String,
        is_raid: bool,
        available_from: i64,
        available_until: i64,
        evidence: Vec<EvidenceRef>,
    },
    ProxyStageCleared {
        activity_id: String,
        stage_id: String,
        evidence: Vec<EvidenceRef>,
    },
    StoryViewed {
        activity_id: String,
        stage_id: String,
        evidence: Vec<EvidenceRef>,
    },
    ShopNavigation {
        activity_id: String,
        fingerprint: String,
        navigation_revision: String,
        status: planner_planning::shop::NavigationStatus,
        evidence: Vec<EvidenceRef>,
    },
    ShopCompleted {
        proof: planner_planning::shop::ShopProof,
        evidence: Vec<EvidenceRef>,
    },
    RewardObserved {
        activity_id: String,
        outcome: planner_planning::rewards::RewardOutcome,
        claim_roi_key: String,
        claim_roi: Option<[u32; 4]>,
        evidence: Vec<EvidenceRef>,
    },
    ProductionApplied {
        intent_id: String,
        business_id: String,
        targets: Vec<planner_planning::daily::ProductionTarget>,
        evidence: Vec<EvidenceRef>,
    },
    WeeklyQuota {
        stage: String,
        current: u64,
        total: u64,
        observed_at_ms: u64,
        evidence: Vec<EvidenceRef>,
    },
    Processed {
        business_id: String,
        operator: String,
        item_id: String,
        quantity: u64,
        evidence: Vec<EvidenceRef>,
    },
    SssSlotCleared {
        season_id: String,
        tower_id: String,
        emergency: bool,
        evidence: Vec<EvidenceRef>,
    },
    SssProxyShortage {
        evidence: Vec<EvidenceRef>,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionOutcome {
    pub attempt_id: String,
    pub status: ExecutionStatus,
    pub businesses: Vec<BusinessResult>,
    pub ledger: Vec<LedgerEvent>,
    pub callback_logs: Vec<String>,
    pub interrupted_businesses: Vec<String>,
    pub reason: Option<String>,
}
