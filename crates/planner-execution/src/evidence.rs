//! Explicit callback evidence keyed by returned Core task ID. Global process
//! success and AllTasksCompleted never establish business facts.
use crate::{
    BusinessResult, BusinessStatus, EvidenceRef, ExecutionOutcome, ExecutionStatus, LedgerEvent,
    Result, invalid,
};
use planner_planning::{
    daily::OrundumIntent,
    expert::ShardRecipe,
    rewards::{RewardMarker, RewardOutcome, roi_from_match},
    shop::ShopPlan,
};
use planner_runtime::core::{CallbackEvent, CoreCapabilities, process_task_name};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};
mod reducer;
mod summarize;
pub use reducer::Reducer;
pub(crate) use summarize::three_star_drops;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopilotEntry {
    pub entry_id: i64,
    pub filename: String,
    pub script_stage_id: String,
    pub game_stage_id: String,
    pub code: String,
    pub is_raid: bool,
    pub script_id: u64,
    pub activity_id: Option<String>,
    pub ledger_stage_id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskGoal {
    Ordinary,
    CreditFight,
    Sss,
    StrongholdBadge {
        attempts: u64,
    },
    /// Farming completion requires battle settlement, not only chain completion.
    Fight,
    ReopenProxy {
        activity_id: String,
        stage_id: String,
        code: String,
        window: (i64, i64),
    },
    Copilot {
        entries: Vec<CopilotEntry>,
    },
    SingleCopilot {
        entry: Box<CopilotEntry>,
    },
    ReopenCopilot {
        entries: Vec<CopilotEntry>,
        window: (i64, i64),
    },
    Reward {
        marker: RewardMarker,
    },
    Shop {
        plan: Box<ShopPlan>,
    },
    Production {
        intent: OrundumIntent,
    },
    InfrastRecipe {
        recipe: ShardRecipe,
    },
    Annihilation {
        stage: String,
    },
    Nodes {
        all: Vec<String>,
        any: Vec<String>,
    },
    Story {
        activity_id: String,
        stage_id: String,
        navigation: String,
    },
    Craft {
        operator: String,
        item_id: String,
        quantity: u64,
    },
}
impl TaskGoal {
    pub(crate) fn shard_recipe(&self) -> Option<ShardRecipe> {
        match self {
            Self::InfrastRecipe { recipe } => Some(*recipe),
            Self::Production { intent } => intent.recipe,
            _ => None,
        }
    }
}

pub(crate) fn native_recipe_name(recipe: ShardRecipe) -> &'static str {
    match recipe {
        ShardRecipe::Orirock => "Orirock",
        ShardRecipe::Device => "Device",
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registration {
    pub task_id: i32,
    pub business_id: String,
    pub core_type: String,
    pub goal: TaskGoal,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainStatus {
    Queued,
    Running,
    Completed,
    Error,
    Stopped,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NodeObservation {
    pub node: String,
    pub reference: EvidenceRef,
    pub result: Option<Value>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtraObservation {
    #[serde(default)]
    pub subtask: String,
    pub what: String,
    pub details: Value,
    pub reference: EvidenceRef,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopilotObservation {
    pub entry: CopilotEntry,
    pub loaded: bool,
    pub outcome: BusinessStatus,
    pub reason: String,
    pub evidence: Vec<EvidenceRef>,
    #[serde(default)]
    pub attempts: Vec<Value>,
    #[serde(default)]
    pub auto_restart: Vec<Value>,
}
impl CopilotObservation {
    pub(crate) fn defeats(&self) -> u8 {
        let defeats = self
            .attempts
            .iter()
            .filter(|attempt| {
                matches!(
                    attempt["outcome"].as_str(),
                    Some("defeat" | "abandoned_leak")
                )
            })
            .count();
        u8::try_from(defeats).unwrap_or(u8::MAX)
    }

    fn new(entry: &CopilotEntry, loaded: bool) -> Self {
        Self {
            entry: entry.clone(),
            loaded,
            outcome: BusinessStatus::Unknown,
            reason: "no_settlement_evidence".into(),
            evidence: vec![],
            attempts: vec![],
            auto_restart: vec![],
        }
    }

    fn observe_battle(&mut self, details: &Value, reference: &EvidenceRef) {
        if details["stage_name"].as_str() != Some(self.entry.script_stage_id.as_str())
            || details["attempt"]
                .as_u64()
                .is_none_or(|attempt| attempt == 0)
        {
            return;
        }
        self.attempts.push(details.clone());
        self.evidence.push(reference.clone());
        let (outcome, reason) = if details["will_restart"] != false {
            (BusinessStatus::Unknown, "no_final_settlement_evidence")
        } else {
            match (
                details["outcome"].as_str(),
                details["stars"].as_u64(),
                details["is_adverse"].as_bool(),
            ) {
                (Some("victory"), Some(3), Some(_))
                | (Some("victory"), Some(0..=2), Some(true)) => {
                    (BusinessStatus::Succeeded, "copilot_battle_result_verified")
                }
                (Some("victory"), Some(0..=2), Some(false)) => {
                    (BusinessStatus::Failed, "copilot_non_perfect_victory")
                }
                (Some("defeat" | "abandoned_leak"), _, _) => {
                    (BusinessStatus::Failed, "explicit_battle_defeat")
                }
                _ => (BusinessStatus::Unknown, "no_final_settlement_evidence"),
            }
        };
        self.outcome = outcome;
        self.reason = reason.into();
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TaskObservation {
    pub registration: Registration,
    pub chain: ChainStatus,
    pub started: bool,
    #[serde(default)]
    pub login_started: Option<EvidenceRef>,
    #[serde(default)]
    pub login_completed: Option<EvidenceRef>,
    pub evidence: Vec<EvidenceRef>,
    pub nodes: Vec<NodeObservation>,
    pub extras: Vec<ExtraObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_infrast_room_attempt_line: Option<u64>,
    pub subtask_errors: u64,
    pub copilot: Vec<CopilotObservation>,
    pub reward_page: bool,
    pub reward_controls: bool,
    pub reward_claimed: bool,
    pub reward_outcome: RewardOutcome,
    pub claim_roi: Option<[u32; 4]>,
    pub shop: crate::shop::PurchaseObservation,
    pub production: BTreeMap<(String, usize), (String, EvidenceRef)>,
    pub production_confirmed: Option<Vec<EvidenceRef>>,
    pub weekly: Option<(u64, u64, EvidenceRef)>,
    pub annihilation_reason: Option<(String, EvidenceRef)>,
}
impl TaskObservation {
    pub(crate) fn infrast_room_confirmed_ms(&self) -> Option<u64> {
        if self.registration.core_type != "Infrast" || self.chain != ChainStatus::Completed {
            return None;
        }
        let started = self.evidence.first()?.line;
        let ended = self.evidence.last()?.line;
        // AssistantChange uses the same callback but updates a separate assignment.
        let confirmation = self.extras.iter().rev().find(|event| {
            event.what == "InfrastConfirmButton"
                && event.subtask != "InfrastAssistantChangeTask"
                && started < event.reference.line
                && event.reference.line < ended
        })?;
        let facility = confirmation.details["facility"].as_str()?;
        if facility.is_empty()
            || confirmation.subtask != format!("Infrast{facility}Task")
            || confirmation.details["index"].as_u64().is_none()
            || self
                .last_infrast_room_attempt_line
                .is_some_and(|line| line >= confirmation.reference.line)
        {
            return None;
        }
        Some(confirmation.reference.observed_at_ms)
    }
}

#[derive(Debug, Default)]
pub struct LogReadReport {
    pub events: u64,
    pub partial_tail: bool,
    pub invalid_line: Option<u64>,
}
pub fn read_log(path: &Path, reducer: &mut Reducer) -> Result<LogReadReport> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut report = LogReadReport::default();
    let mut total = 0u64;
    let mut physical_line = 0u64;
    loop {
        let mut line = Vec::new();
        let n = Read::by_ref(&mut reader)
            .take(4 * 1024 * 1024 + 1)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            break;
        }
        physical_line += 1;
        total += n as u64;
        if n > 4 * 1024 * 1024 || total > 512 * 1024 * 1024 || report.events >= 1000000 {
            report.invalid_line = Some(physical_line);
            break;
        }
        if !line.ends_with(b"\n") {
            report.partial_tail = true;
            break;
        }
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let event: CallbackEvent = match serde_json::from_slice(&line) {
            Ok(v) => v,
            Err(_) => {
                report.invalid_line = Some(physical_line);
                break;
            }
        };
        let reference = EvidenceRef {
            log: path.to_string_lossy().into_owned(),
            line: physical_line,
            observed_at_ms: u64::try_from(event.received_at_ms)
                .map_err(|_| invalid("callback timestamp outside milliseconds range"))?,
        };
        if reducer.consume(&event, reference).is_err() {
            report.invalid_line = Some(physical_line);
            break;
        }
        report.events += 1;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infrast_timestamp_ignores_assistant_and_requires_last_room_to_be_confirmed() {
        let dorm = json!({
            "what": "InfrastConfirmButton", "subtask": "InfrastDormTask",
            "details": {"facility": "Dorm", "index": 3}
        });
        let assistant = json!({
            "what": "InfrastConfirmButton", "subtask": "InfrastAssistantChangeTask",
            "details": {"facility": "Control", "index": 0}
        });
        let click =
            json!({"subtask": "ProcessTask", "details": {"task": "InfrastDormConfirmButton"}});
        let next_room = json!({
            "what": "CustomInfrastRoomOperators", "subtask": "InfrastDormTask",
            "details": {"facility": "Dorm", "index": 4}
        });
        for (extra, expected) in [
            (None, Some(2000)),
            (Some((20001, click.clone())), None),
            (Some((20003, next_room)), None),
            (Some((20003, json!({"what": "InfrastConfirmButton"}))), None),
        ] {
            let mut reducer = Reducer::default();
            reducer
                .register(Registration {
                    task_id: 7,
                    business_id: "task:0".into(),
                    core_type: "Infrast".into(),
                    goal: TaskGoal::Ordinary,
                })
                .unwrap();
            for (i, (message, mut payload)) in [
                Some((10001, json!({}))),
                Some((20001, click.clone())),
                Some((20003, dorm.clone())),
                extra,
                Some((20003, assistant.clone())),
                Some((10002, json!({}))),
            ]
            .into_iter()
            .enumerate()
            .filter_map(|(i, event)| event.map(|event| (i, event)))
            {
                payload["taskid"] = json!(7);
                payload["taskchain"] = json!("Infrast");
                let ms = i as u64 * 1000;
                reducer
                    .consume(
                        &CallbackEvent {
                            message,
                            payload,
                            received_at_ms: u128::from(ms),
                        },
                        EvidenceRef {
                            log: "callbacks.jsonl".into(),
                            line: i as u64 + 1,
                            observed_at_ms: ms,
                        },
                    )
                    .unwrap();
            }
            assert_eq!(
                reducer.task(7).unwrap().infrast_room_confirmed_ms(),
                expected
            );
        }
    }
}
