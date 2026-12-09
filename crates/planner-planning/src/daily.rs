pub use crate::business::{
    AdmittedBusiness, BusinessKind, BusinessScope, LifecyclePhase, PreparationActivityScope,
    PreparationDiagnostic, PreparedState,
};
use crate::{
    EvidenceRequirement, Inventory, Result,
    activity::{ActivityData, local_time},
    array,
    expert::{InfrastDecision, InfrastObservation, decide_infrast, enter_orundum},
    farming::{FarmingAccess, FarmingContinuation, FarmingDecision, FarmingPolicy},
    invalid, object,
    processing::{self},
};
use chrono::Timelike;
use planner_core::config::{
    CoreOptions, CoreParameters, PlanIndex, Schedule, Strategy, is_annihilation_stage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
mod builder;
mod prepare;
pub use builder::{build_daily_plan, sidestory_fight_slot};
pub use prepare::{
    FullDailyContext, PlayerSnapshot, eligible_task_indices, prepare_daily, restrict_activity,
};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", content = "content", rename_all = "snake_case")]
pub enum Attachment {
    Json(Value),
    Png(Vec<u8>),
}
#[derive(Default, Clone, Debug)]
pub struct FrozenSources {
    pub invalid_plans: BTreeMap<PathBuf, String>,
    pub documents: BTreeMap<PathBuf, Value>,
    pub images: BTreeMap<PathBuf, Vec<u8>>,
}
impl FrozenSources {
    pub fn insert_json_bytes(&mut self, path: PathBuf, bytes: &[u8]) -> Result<()> {
        let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
        let value: Value =
            serde_json::from_slice(bytes).map_err(|_| invalid("invalid frozen JSON file"))?;
        object(&value)?;
        self.documents.insert(path, value);
        Ok(())
    }
    fn document(&self, path: &Path) -> Result<&Value> {
        self.documents
            .get(path)
            .ok_or_else(|| invalid(format!("frozen source missing: {}", path.display())))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoreTask {
    pub business_id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub task_type: String,
    pub params: BTreeMap<String, Value>,
}
impl CoreTask {
    /// The planner's admitted stage determines which callbacks can prove this business.
    pub fn annihilation_stage(&self) -> Option<&str> {
        let stage = self.params.get("stage")?.as_str()?;
        (self.task_type == "Fight" && is_annihilation_stage(Some(stage))).then_some(stage)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionTarget {
    pub facility: String,
    pub index: usize,
    pub product: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OrundumIntent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<crate::expert::ShardRecipe>,
    pub intent_id: String,
    pub business_id: String,
    pub targets: Vec<ProductionTarget>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BusinessFailure {
    pub id: String,
    pub kind: String,
    pub reason: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DailyPlan {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub normal_zone_completions: Vec<crate::progress::NormalZoneCompletion>,
    #[serde(default)]
    pub businesses: Vec<AdmittedBusiness>,
    #[serde(default)]
    pub diagnostics: Vec<PreparationDiagnostic>,
    #[serde(default)]
    pub activity_scope: Vec<PreparationActivityScope>,
    pub tasks: Vec<CoreTask>,
    pub options: CoreOptions,
    #[serde(default, skip_serializing_if = "CoreParameters::is_empty")]
    pub core: CoreParameters,
    pub client_type: Option<String>,
    pub attachments: BTreeMap<String, Attachment>,
    pub resource_tasks: BTreeMap<String, Value>,
    pub resource_images: BTreeMap<String, String>,
    pub decisions: Vec<InfrastDecision>,
    pub farming: Vec<FarmingDecision>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub farming_continuations: BTreeMap<String, FarmingContinuation>,
    pub processing: Vec<processing::ProcessingPhase>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sss: Vec<crate::sss::Formation>,
    pub orundum: Option<OrundumIntent>,
    #[serde(default)]
    pub processing_preparation_failed: bool,
    pub failures: Vec<BusinessFailure>,
    pub evidence_required: Vec<EvidenceRequirement>,
    pub annihilation: Option<crate::annihilation::AnnihilationDecision>,
    pub annihilation_rescue: Option<crate::rescue::RescueContext>,
    pub clearance: Option<crate::clearance::ClearancePlan>,
    pub shops: Vec<crate::shop::ShopPhase>,
    pub shop_contexts: Vec<crate::shop::ShopPlan>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shop_medicine: BTreeMap<String, String>,
}
pub struct ProcessingContext<'a> {
    pub catalog: &'a Value,
    pub catalog_commit: &'a str,
    pub inventory: &'a Inventory,
    pub roster: Option<&'a crate::copilot::OperatorRoster>,
}
type CompletedStages = BTreeMap<String, BTreeSet<crate::catalog::StageKey>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SssAutoSlot {
    pub tower_id: String,
    pub stage_name: String,
    pub emergency: bool,
    pub copilot_document: Option<Value>,
}

pub struct SssAutoInput {
    pub reward_complete: bool,
    pub season: Option<crate::sss::ActiveSssSeason>,
    /// Unrecorded big-cycle slots in execution order (map1 normal/emergency, map2 normal/emergency).
    pub pending_slots: Vec<SssAutoSlot>,
    /// Target (tower_id, stage_name) for small-cycle PRTS proxy (`全权委托`).
    pub proxy_target: Option<(String, String)>,
    /// Number of PRTS proxy runs needed to cap small-cycle rewards (0..=2).
    pub proxy_runs: u8,
}

pub struct DailyInputs<'a> {
    pub observation: Option<&'a InfrastObservation>,
    pub activity: Option<&'a ActivityData>,
    pub inventory: Option<&'a Inventory>,
    pub pending: Option<&'a BTreeSet<String>>,
    pub manual_entry: Option<&'a str>,
    /// Frozen external recipe catalog and inventory; operator/target selection
    /// always comes from this schedule's task configuration.
    pub processing: Option<ProcessingContext<'a>>,
    pub weekly_progress: Option<&'a crate::annihilation::WeeklyProgress>,
    pub clearance: Option<&'a crate::clearance::PreparedClearance>,
    pub shops: &'a [crate::shop::ShopPlan],
    pub catalog: Option<&'a crate::catalog::GameCatalog>,
    pub completed: Option<&'a CompletedStages>,
    pub normal_observations: &'a [crate::progress::NormalZoneCompletion],
    pub annihilation_rescue: Option<&'a crate::rescue::RescueContext>,
    pub preparation_failures: &'a BTreeMap<String, BusinessFailure>,
    pub processing_failure: Option<&'a str>,
    pub sss_roster: Option<&'a crate::copilot::OperatorRoster>,
    pub sss_auto: Option<&'a SssAutoInput>,
}
impl Default for DailyInputs<'_> {
    fn default() -> Self {
        static FAILURES: std::sync::LazyLock<BTreeMap<String, BusinessFailure>> =
            std::sync::LazyLock::new(BTreeMap::new);
        Self {
            observation: None,
            activity: None,
            inventory: None,
            pending: None,
            manual_entry: None,
            processing: None,
            weekly_progress: None,
            clearance: None,
            shops: &[],
            catalog: None,
            completed: None,
            normal_observations: &[],
            annihilation_rescue: None,
            preparation_failures: &FAILURES,
            processing_failure: None,
            sss_roster: None,
            sss_auto: None,
        }
    }
}
pub fn select_plan(document: &Value, now: i64, explicit: Option<u32>) -> Result<usize> {
    let plans = array(document, "plans")?;
    if plans.is_empty() || plans.iter().any(|p| !p.is_object()) {
        return Err(invalid("native Infrast plans must be nonempty objects"));
    }
    if let Some(index) = explicit {
        return if (index as usize) < plans.len() {
            Ok(index as usize)
        } else {
            Err(invalid("Infrast plan_index is outside plans"))
        };
    }
    if plans.len() == 1 && plans[0].get("period").is_none() {
        return Ok(0);
    }
    let now = local_time(now)?;
    let minute = now.hour() * 60 + now.minute();
    let mut matches = Vec::new();
    for (index, plan) in plans.iter().enumerate() {
        let periods = array(plan, "period")?;
        if periods.is_empty() {
            return Err(invalid(
                "automatic Infrast selection needs every plan period",
            ));
        }
        let mut matched = false;
        for period in periods {
            let pair = period
                .as_array()
                .filter(|p| p.len() == 2)
                .ok_or_else(|| invalid("Infrast period must contain two HH:MM values"))?;
            let mut times = Vec::new();
            for value in pair {
                let value = value.as_str().ok_or_else(|| invalid("Infrast HH:MM"))?;
                let time = planner_core::config::parse_time(value)
                    .map_err(|_| invalid("Infrast HH:MM"))?;
                times.push(time.hour() * 60 + time.minute());
            }
            let (start, end) = (times[0], times[1]);
            matched |= if start <= end {
                start <= minute && minute <= end
            } else {
                minute >= start || minute <= end
            };
        }
        if matched {
            matches.push(index);
        }
    }
    if matches.len() != 1 {
        return Err(invalid(
            "current time must match exactly one native Infrast period",
        ));
    }
    Ok(matches[0])
}
pub fn production_targets(document: &Value, index: usize) -> Result<Vec<ProductionTarget>> {
    let plans = array(document, "plans")?;
    let plan = plans
        .get(index)
        .ok_or_else(|| invalid("production plan index"))?;
    let rooms = plan
        .get("rooms")
        .ok_or_else(|| invalid("production rooms"))?;
    let mut targets = Vec::new();
    for (room, facility) in [("manufacture", "Mfg"), ("trading", "Trade")] {
        for (index, v) in array(rooms, room)?.iter().enumerate() {
            if v.get("skip").is_some_and(|v| v != &Value::Bool(false)) {
                return Err(invalid("production target room cannot skip"));
            }
            let product = match v.get("product").and_then(Value::as_str) {
                Some("Battle Record") => "record",
                Some("Pure Gold") => "gold",
                Some("Originium Shard") => "shard",
                Some("LMD") => "money",
                Some("Orundum") => "orundum",
                _ => return Err(invalid("unsupported production product")),
            };
            targets.push(ProductionTarget {
                facility: facility.into(),
                index,
                product: product.into(),
            });
        }
    }
    let counts = |facility: &str| {
        let mut m = BTreeMap::new();
        for t in &targets {
            if t.facility == facility {
                *m.entry(t.product.as_str()).or_insert(0) += 1;
            }
        }
        m
    };
    if counts("Mfg") != BTreeMap::from([("shard", 1), ("gold", 2), ("record", 1)])
        || counts("Trade") != BTreeMap::from([("money", 1), ("orundum", 1)])
    {
        return Err(invalid(
            "manual orundum requires exact 243 production layout",
        ));
    }
    Ok(targets)
}
pub fn validate_png(bytes: &[u8]) -> Result<()> {
    if bytes.len() > 2 * 1024 * 1024 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(invalid("private PNG signature or size"));
    }
    let mut offset = 8;
    let mut count = 0;
    let mut idat = false;
    while offset + 12 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let end = offset
            .checked_add(length)
            .and_then(|n| n.checked_add(12))
            .filter(|n| *n <= bytes.len())
            .ok_or_else(|| invalid("truncated private PNG chunk"))?;
        let kind = &bytes[offset + 4..offset + 8];
        let content = &bytes[offset + 8..end - 4];
        let crc = u32::from_be_bytes(bytes[end - 4..end].try_into().unwrap());
        if crc32fast::hash(&bytes[offset + 4..end - 4]) != crc {
            return Err(invalid("private PNG CRC"));
        }
        if count == 0 {
            if kind != b"IHDR" || length != 13 {
                return Err(invalid("private PNG IHDR"));
            }
            let w = u32::from_be_bytes(content[..4].try_into().unwrap());
            let h = u32::from_be_bytes(content[4..8].try_into().unwrap());
            if w == 0 || h == 0 || w > 4096 || h > 4096 || u64::from(w) * u64::from(h) > 4194304 {
                return Err(invalid("private PNG dimensions"));
            }
        }
        count += 1;
        idat |= kind == b"IDAT";
        offset = end;
        if kind == b"IEND" {
            if length != 0 || offset != bytes.len() || !idat {
                return Err(invalid("private PNG end"));
            }
            return Ok(());
        }
    }
    Err(invalid("private PNG missing end"))
}
