//! Admitted business identity is authored by planning, never inferred by execution/actor.
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecyclePhase {
    Startup,
    CloseDown,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BusinessKind {
    Configured {
        task_index: usize,
        task_type: String,
    },
    Reward {
        activity_id: String,
        /// Schedule position that owns this SideStory receipt. Older manifests omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fight_task_index: Option<usize>,
    },
    Lifecycle {
        phase: LifecyclePhase,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusinessScope {
    Occurrence,
    Attempt,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PreparedState {
    Ready,
    Skipped { reason: String },
    Failed { reason: String },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdmittedBusiness {
    pub id: String,
    pub kind: BusinessKind,
    pub scope: BusinessScope,
    pub state: PreparedState,
    pub dependencies: Vec<String>,
}
impl AdmittedBusiness {
    pub fn selectable(&self) -> bool {
        self.scope == BusinessScope::Occurrence
            && !matches!(self.kind, BusinessKind::Lifecycle { .. })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparationDiagnostic {
    pub kind: String,
    pub reason: String,
    pub owners: Vec<String>,
}

/// Frozen public activity identity, retained even when a catalog cannot enumerate rewards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreparationActivityScope {
    pub key: String,
    pub name: String,
    pub available_from: i64,
    pub available_until: i64,
    pub activity_ids: Vec<String>,
}
