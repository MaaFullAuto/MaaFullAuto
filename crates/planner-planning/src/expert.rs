use crate::{Error, Inventory, Result, array, invalid, number, text};
use planner_core::config::workspace::InfrastInventory;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::PathBuf};
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfrastMode {
    Normal,
    ThreeGold,
    Orundum,
    SellOnly,
}
impl InfrastMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::ThreeGold => "three_gold",
            Self::Orundum => "orundum",
            Self::SellOnly => "sell_only",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShardRecipe {
    Orirock,
    Device,
}
impl ShardRecipe {
    fn material(self) -> (&'static str, &'static str, u64) {
        match self {
            Self::Orirock => ("30012", "固源岩", 2),
            Self::Device => ("30062", "装置", 1),
        }
    }
    fn may_enter(self, depot: &BTreeMap<String, u64>, policy: &InfrastInventory) -> Result<bool> {
        let minimum = match self {
            Self::Orirock => policy.rock_enter,
            Self::Device => policy.device_enter,
        };
        Ok(count(depot, self.material().0)? > minimum)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InfrastDecision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<ShardRecipe>,
    pub mode: InfrastMode,
    pub file: PathBuf,
    pub reason: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InfrastObservation {
    pub depot: BTreeMap<String, u64>,
    pub mode: InfrastMode,
    pub recipe: Option<ShardRecipe>,
    pub queued_shards: u64,
    pub store_ts: i64,
}
fn count(depot: &BTreeMap<String, u64>, id: &str) -> Result<u64> {
    depot
        .get(id)
        .copied()
        .ok_or_else(|| Error::MissingStock(id.into()))
}
pub fn enter_orundum(
    observation: &InfrastObservation,
    file: PathBuf,
    policy: &InfrastInventory,
) -> Result<InfrastDecision> {
    policy.validate().map_err(|e| invalid(e.to_string()))?;
    let mut selected = None;
    for recipe in [ShardRecipe::Orirock, ShardRecipe::Device] {
        if recipe.may_enter(&observation.depot, policy)? {
            selected = Some(recipe);
            break;
        }
    }
    let recipe = selected.ok_or_else(|| invalid("orundum_entry_materials_insufficient"))?;
    if count(&observation.depot, "4001")? < policy.lmd_min {
        return Err(invalid("orundum_entry_lmd_insufficient"));
    }
    Ok(InfrastDecision {
        mode: InfrastMode::Orundum,
        recipe: Some(recipe),
        file,
        reason: "手动搓玉请求：按库存明确选择配方".into(),
    })
}
fn gold_entry(gold: u64, policy: &InfrastInventory) -> InfrastMode {
    if gold < policy.gold_low {
        InfrastMode::ThreeGold
    } else {
        InfrastMode::Normal
    }
}
pub fn decide_infrast(
    observation: &InfrastObservation,
    files: &BTreeMap<String, PathBuf>,
    policy: &InfrastInventory,
) -> Result<InfrastDecision> {
    policy.validate().map_err(|e| invalid(e.to_string()))?;
    if files.len() != 4
        || ["normal", "three_gold", "orundum", "sell_only"]
            .iter()
            .any(|k| !files.contains_key(*k))
        || files.values().any(|p| p.file_name().is_none())
    {
        return Err(invalid("all four concrete Infrast plans are required"));
    }
    let select = |mode: InfrastMode, reason: String| InfrastDecision {
        mode,
        recipe: None,
        file: files[mode.key()].clone(),
        reason,
    };
    let depot = &observation.depot;
    let current = observation.mode;
    if current == InfrastMode::Orundum {
        let recipe = observation
            .recipe
            .ok_or_else(|| invalid("actual shard recipe is required"))?;
        let (stop, alternate) = match recipe {
            ShardRecipe::Orirock => (policy.rock_exit, ShardRecipe::Device),
            ShardRecipe::Device => (policy.device_exit, ShardRecipe::Orirock),
        };
        let (id, name, unit_cost) = recipe.material();
        let stock = count(depot, id)?;
        let reserved = observation
            .queued_shards
            .checked_mul(unit_cost)
            .ok_or_else(|| invalid("shard queue material overflow"))?;
        let available = stock
            .checked_add(reserved)
            .ok_or_else(|| invalid("shard material total overflow"))?;
        let lmd = count(depot, "4001")?;
        let reason = if lmd < policy.lmd_min {
            format!("龙门币 {lmd} < {}", policy.lmd_min)
        } else if available >= stop {
            let mut decision = select(
                current,
                format!("{name}仓库 {stock} + 在途 {reserved} 达到退出线 {stop}，继续搓玉"),
            );
            decision.recipe = Some(recipe);
            return Ok(decision);
        } else if alternate.may_enter(depot, policy)? {
            let mut decision = select(
                current,
                format!(
                    "{name}仓库 {stock} + 在途 {reserved} 低于退出线 {stop}，切换为{}配方",
                    alternate.material().1
                ),
            );
            decision.recipe = Some(alternate);
            return Ok(decision);
        } else {
            format!("{name}仓库 {stock} + 在途 {reserved} 低于退出线 {stop}，另一种材料未过切入线")
        };
        let shards = count(depot, "3141")?;
        if shards > policy.shards_high {
            return Ok(select(
                InfrastMode::SellOnly,
                format!(
                    "{reason}；停止搓玉，源石碎片 {shards} > {}，只卖不搓",
                    policy.shards_high
                ),
            ));
        }
        let gold = count(depot, "3003")?;
        return Ok(select(
            gold_entry(gold, policy),
            format!("{reason}；停止搓玉，按赤金数量 {gold} 选择基建"),
        ));
    }
    let shards = count(depot, "3141")?;
    if shards > policy.shards_high {
        return Ok(select(
            InfrastMode::SellOnly,
            format!(
                "非搓玉模式下源石碎片 {shards} > {}，只卖不搓",
                policy.shards_high
            ),
        ));
    }
    if current == InfrastMode::SellOnly && shards >= policy.shards_low {
        return Ok(select(
            current,
            format!("源石碎片 {shards} >= {}，继续只卖不搓", policy.shards_low),
        ));
    }
    let gold = count(depot, "3003")?;
    if current == InfrastMode::SellOnly {
        return Ok(select(
            gold_entry(gold, policy),
            format!(
                "源石碎片 {shards} < {}，按赤金数量 {gold} 选择基建",
                policy.shards_low
            ),
        ));
    }
    if current == InfrastMode::Normal && gold < policy.gold_low {
        return Ok(select(
            InfrastMode::ThreeGold,
            format!("赤金 {gold} < {}，转三赤金", policy.gold_low),
        ));
    }
    if current == InfrastMode::ThreeGold && gold > policy.gold_high {
        return Ok(select(
            InfrastMode::Normal,
            format!("赤金 {gold} > {}，转两赤金", policy.gold_high),
        ));
    }
    Ok(select(
        current,
        "赤金数量未触发切换阈值，保持当前基建".into(),
    ))
}
/// Only the four documented 243 layouts qualify. A selected file never counts
/// as applied production. Old storeTs is valid; missing/future storeTs is not.
pub fn observe_infrast(cultivate: &Value, player: &Value, now: i64) -> Result<InfrastObservation> {
    let ts = number(&player["status"], "storeTs")?;
    if ts <= 0 || ts > now {
        return Err(invalid("invalid production storeTs"));
    }
    let inventory = Inventory::observe(cultivate)?;
    let b = &player["building"];
    let formulas = crate::object(&player["manufactureFormulaInfoMap"])?;
    let mut products: BTreeMap<String, u32> = BTreeMap::new();
    let mut shard_production = None;
    for factory in array(b, "manufactures")? {
        let id = factory
            .get("formulaId")
            .ok_or_else(|| invalid("formulaId"))?;
        let id = id
            .as_str()
            .map(str::to_owned)
            .or_else(|| id.as_i64().map(|i| i.to_string()))
            .ok_or_else(|| invalid("formulaId"))?;
        let formula = formulas
            .get(&id)
            .ok_or_else(|| invalid("unknown manufacture formula"))?;
        let product = text(formula, "itemId")?;
        if product == "3141" {
            shard_production = Some((factory, formula));
        }
        *products.entry(product).or_default() += 1;
    }
    let mut strategies: BTreeMap<String, u32> = BTreeMap::new();
    for trade in array(b, "tradings")? {
        *strategies.entry(text(trade, "strategy")?).or_default() += 1;
    }
    let expected = |v: &[(&str, u32)]| {
        v.iter()
            .map(|(k, n)| (k.to_string(), *n))
            .collect::<BTreeMap<_, _>>()
    };
    let mut recipe = None;
    let mut queued_shards = 0;
    let mode = if products == expected(&[("3141", 1), ("3003", 2), ("2003", 1)])
        && strategies == expected(&[("O_GOLD", 1), ("O_DIAMOND", 1)])
    {
        let (factory, formula) =
            shard_production.ok_or_else(|| invalid("missing shard factory"))?;
        queued_shards = factory["remain"]
            .as_u64()
            .ok_or_else(|| invalid("invalid shard queue remain"))?;
        let mut rock = false;
        let mut device = false;
        if let Some(costs) = formula.get("costs") {
            for cost in costs.as_array().ok_or_else(|| invalid("shard costs"))? {
                let id = text(cost, "id")?;
                rock |= id == "30012";
                device |= id == "30062";
            }
        }
        if rock == device {
            return Err(invalid("ambiguous shard recipe"));
        }
        recipe = Some(if rock {
            ShardRecipe::Orirock
        } else {
            ShardRecipe::Device
        });
        InfrastMode::Orundum
    } else if products == expected(&[("3003", 2), ("2003", 2)])
        && strategies == expected(&[("O_GOLD", 1), ("O_DIAMOND", 1)])
    {
        InfrastMode::SellOnly
    } else if products == expected(&[("3003", 3), ("2003", 1)])
        && strategies == expected(&[("O_GOLD", 2)])
    {
        InfrastMode::ThreeGold
    } else if products == expected(&[("3003", 2), ("2003", 2)])
        && strategies == expected(&[("O_GOLD", 2)])
    {
        InfrastMode::Normal
    } else {
        return Err(invalid("production does not match a supported 243 layout"));
    };
    let mut depot = inventory.explicit_counts().clone();
    // This inventory was fully parsed: absent items are confirmed zero, not
    // missing observations. Explicit policy inputs still reject unknown counts.
    for id in ["3003", "3141", "30012", "30062", "4001"] {
        depot
            .entry(id.into())
            .or_insert_with(|| inventory.count(id));
    }
    Ok(InfrastObservation {
        depot,
        mode,
        recipe,
        queued_shards,
        store_ts: ts,
    })
}
