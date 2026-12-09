//! Pure decisions over frozen observations. A Plan is an execution request,
//! never evidence that a task or game action succeeded. All data and bytes are
//! supplied by the caller. Graph overrides are read explicitly before planning.
pub mod activity;
pub mod annihilation;
pub mod automatic;
mod business;
pub mod catalog;
pub mod clearance;
pub mod copilot;
pub mod daily;
pub mod expert;
pub mod farming;
pub mod graph_assets;
pub mod private_graph;
pub mod processing;
pub mod progress;
pub mod rescue;
pub mod rewards;
pub mod shop;
pub mod sss;
pub mod stronghold;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("invalid or missing planning data: {0}")]
    Data(String),
    #[error("{0}")]
    GraphAsset(String),
    #[error("inventory observation missing: {0}")]
    MissingStock(String),
    #[error("no configured fallback stage is open")]
    FallbackUnavailable,
}
pub type Result<T> = std::result::Result<T, Error>;
pub(crate) fn invalid(s: impl Into<String>) -> Error {
    Error::Data(s.into())
}
pub(crate) fn object(v: &Value) -> Result<&serde_json::Map<String, Value>> {
    v.as_object().ok_or_else(|| invalid("object expected"))
}
pub(crate) fn array<'a>(v: &'a Value, k: &str) -> Result<&'a Vec<Value>> {
    v.get(k).and_then(Value::as_array).ok_or_else(|| invalid(k))
}
pub(crate) fn text(v: &Value, k: &str) -> Result<String> {
    v.get(k)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| invalid(k))
}
pub(crate) fn number(v: &Value, k: &str) -> Result<i64> {
    v.get(k).and_then(Value::as_i64).ok_or_else(|| invalid(k))
}
/// A successfully parsed *complete* snapshot. Absent items are confirmed zero.
/// Constructing this from incomplete/failed JSON is intentionally impossible.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<String,u64>")]
pub struct Inventory(BTreeMap<String, u64>);
impl TryFrom<BTreeMap<String, u64>> for Inventory {
    type Error = Error;
    fn try_from(v: BTreeMap<String, u64>) -> Result<Self> {
        if v.keys().any(|s| s.is_empty()) {
            return Err(invalid("empty inventory item ID"));
        }
        Ok(Self(v))
    }
}
impl Inventory {
    pub fn observe(cultivate: &Value) -> Result<Self> {
        let mut items = BTreeMap::new();
        for v in array(cultivate, "items")? {
            let id = text(v, "id")?;
            let raw = v.get("count").ok_or_else(|| invalid("inventory count"))?;
            let count = raw
                .as_u64()
                .or_else(|| {
                    raw.as_str()
                        .filter(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
                        .and_then(|s| s.parse::<u64>().ok())
                })
                .ok_or_else(|| invalid("inventory count must be nonnegative integer"))?;
            if id.is_empty() || items.insert(id, count).is_some() {
                return Err(invalid("duplicate or empty inventory item ID"));
            }
        }
        Ok(Self(items))
    }
    pub fn count(&self, id: &str) -> u64 {
        self.0.get(id).copied().unwrap_or(0)
    }
    pub fn explicit_counts(&self) -> &BTreeMap<String, u64> {
        &self.0
    }
    pub(crate) fn credit_drops(&mut self, drops: BTreeMap<String, u64>) {
        for (item, quantity) in drops {
            let stock = self.0.entry(item).or_default();
            *stock = stock.saturating_add(quantity);
        }
    }
}
/// Conditions the executor must establish from live evidence, not chain success.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvidenceRequirement {
    BattleSettlement {
        activity_id: String,
        script_id: u64,
        script_stage_id: String,
        game_stage_id: String,
        is_raid: bool,
        filename: String,
    },
    StoryViewing {
        activity_id: String,
        stage_id: String,
        navigation: String,
    },
    TutorialBarrier {
        activity_id: String,
        stage_id: String,
    },
    ShopCompletion {
        activity_id: String,
        fingerprint: String,
        navigation: String,
    },

    RewardReceipt {
        business_id: String,
        activity_id: String,
        navigation: String,
    },

    ProductionApplied {
        business_id: String,
        targets: BTreeMap<String, String>,
        observation_after: i64,
    },
    ProcessingOutput {
        business_id: String,
        operator: String,
        item_id: String,
        quantity: u64,
    },
    TaskOutcome {
        business_id: String,
        task_type: String,
    },
}
