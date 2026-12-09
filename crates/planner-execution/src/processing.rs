//! Workshop crafting loop using the admitted Skland inventory and a shared Core session,
//! including Nine-Colored Deer causality padding and guaranteed-byproduct crit execution.
mod causality;

use crate::{
    Result,
    driver::{Driver, completed, has_node},
    evidence::TaskGoal,
    invalid, png,
};
use planner_core::config::NINE_COLORED_DEER;
use planner_planning::processing::{
    NineColoredDeerPlan, PaddingRecipe, ProcessingPhase, Recipe, WorkshopTab, max_padding_crafts,
    max_target_crafts, next_crit_recipe, next_recipe,
};
use planner_runtime::core::Task;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    time::Duration,
};

pub(crate) const DEER_CAUSALITY_THRESHOLD: u64 = 40;
const DEER_MAX_MOOD: u64 = 24;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CraftResult {
    pub operator: String,
    pub item_id: Option<String>,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantity: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessingReport {
    pub stock: BTreeMap<String, u64>,
    pub results: Vec<CraftResult>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectedRecipe {
    Target(usize),
    Padding(usize),
}

impl SelectedRecipe {
    fn nodes(self) -> (String, String, String) {
        let (prefix, pos) = match self {
            Self::Target(pos) => ("", pos),
            Self::Padding(pos) => ("Pad", pos),
        };
        (
            format!("{prefix}FindRecipe{pos}"),
            format!("{prefix}Recipe{pos}"),
            format!("{prefix}Material{pos}"),
        )
    }
}

/// Pure Mower-style batch cap for a Nine-Colored Deer padding craft at `causality <= 35` (`gap >= 5`).
/// Guarantees `batch * mood_cost < gap`, so padding never crosses 40 and wastes the guarantee.
pub(crate) fn padding_batch_size(causality: u8, mood_cost: u64, max_by_stock: u64) -> u64 {
    let gap = DEER_CAUSALITY_THRESHOLD.saturating_sub(u64::from(causality));
    if gap < 5 || mood_cost == 0 || max_by_stock == 0 {
        return 0;
    }
    let by_gap = gap.div_ceil(mood_cost).saturating_sub(1);
    let by_mood_cap = (DEER_MAX_MOOD / mood_cost).max(1);
    by_gap.min(by_mood_cap).min(max_by_stock)
}

fn step(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    node: &str,
    business: &str,
) -> Result<crate::evidence::TaskObservation> {
    driver.step(&phase.navigation, node, business)
}

fn verified(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    node: &str,
    business: &str,
) -> Result<bool> {
    let observation = step(driver, phase, node, business)?;
    Ok(completed(&observation) && has_node(&observation, node))
}

fn read_quantity(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    business: &str,
) -> Result<Option<u64>> {
    let observation = step(driver, phase, "Quantity", business)?;
    if !completed(&observation) {
        return Ok(None);
    }
    let values: Vec<_> = observation
        .nodes
        .iter()
        .filter(|n| n.node.rsplit('@').next() == Some("Quantity"))
        .filter_map(|n| n.result.as_ref().and_then(|v| v["text"].as_str()))
        .collect();
    if values.len() != 1 || values[0].is_empty() || !values[0].bytes().all(|b| b.is_ascii_digit()) {
        return Ok(None);
    }
    let quantity: u64 = values[0]
        .parse()
        .map_err(|_| invalid("craft quantity overflow"))?;
    Ok(Some(quantity))
}

fn set_quantity(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    desired: u64,
    business: &str,
) -> Result<Option<u64>> {
    let Some(mut quantity) = read_quantity(driver, phase, business)? else {
        return Ok(None);
    };
    if quantity == 0 || quantity == desired {
        return Ok(Some(quantity));
    }
    for _ in 0..100 {
        if quantity == desired {
            return Ok(Some(quantity));
        }
        if quantity > desired {
            if !(2..=99).contains(&quantity) || !verified(driver, phase, "Decrease", business)? {
                return Ok(None);
            }
            let Some(next) = read_quantity(driver, phase, business)? else {
                return Ok(None);
            };
            if next >= quantity {
                return Ok(None);
            }
            quantity = next;
        } else {
            if quantity >= 99 || !verified(driver, phase, "Increase", business)? {
                return Ok(None);
            }
            let Some(next) = read_quantity(driver, phase, business)? else {
                return Ok(None);
            };
            if next <= quantity {
                // In-game craftable quantity hit its ceiling (e.g. live ingredient cap).
                return Ok(Some(quantity));
            }
            if next > desired {
                quantity = next;
                continue;
            }
            quantity = next;
        }
    }
    Ok(None)
}

fn select_recipe(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    target: SelectedRecipe,
    tab: WorkshopTab,
    current: &mut Option<SelectedRecipe>,
    business: &str,
) -> Result<&'static str> {
    let (find, recipe_node, material_node) = target.nodes();
    if *current != Some(target) {
        if tab == WorkshopTab::Evolve {
            if !verified(driver, phase, "RecipeList", business)? {
                return Ok("unknown");
            }
        } else {
            if !verified(driver, phase, "OpenRecipeList", business)?
                || !verified(driver, phase, tab.node_name(), business)?
            {
                return Ok("unknown");
            }
        }
        let mut observation = step(driver, phase, &find, business)?;
        if !completed(&observation) {
            return Ok("unknown");
        }
        if !has_node(&observation, &recipe_node) {
            for _ in 0..10 {
                if !verified(driver, phase, "Top", business)? {
                    return Ok("unknown");
                }
            }
            for _ in 0..20 {
                observation = step(driver, phase, &find, business)?;
                if !completed(&observation) {
                    return Ok("unknown");
                }
                if has_node(&observation, &recipe_node) {
                    break;
                }
            }
            if !has_node(&observation, &recipe_node) {
                return Ok("unknown");
            }
        }
    }
    if !verified(driver, phase, &material_node, business)? {
        return Ok(if verified(driver, phase, "Locked", business)? {
            "locked"
        } else {
            "unknown"
        });
    }
    *current = Some(target);
    Ok("ready")
}

#[allow(clippy::too_many_arguments)]
fn craft_with_quantity(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    target: SelectedRecipe,
    tab: WorkshopTab,
    item_id: &str,
    desired_qty: u64,
    current: &mut Option<SelectedRecipe>,
    business: &str,
    operator: &str,
) -> Result<(&'static str, u64)> {
    let selected = select_recipe(driver, phase, target, tab, current, business)?;
    if selected != "ready" {
        return Ok((selected, 0));
    }
    let Some(mut qty) = read_quantity(driver, phase, business)? else {
        return Ok(("unknown", 0));
    };
    if qty == 0 {
        let probe = step(driver, phase, "Probe", business)?;
        if !completed(&probe) {
            return Ok(("unknown", 0));
        }
        if has_node(&probe, "LowMood") {
            return Ok(("low_mood", 0));
        }
        if has_node(&probe, "NoOperator") || has_node(&probe, "Unavailable") {
            return Ok(("unavailable", 0));
        }
        if !has_node(&probe, "Workshop") {
            return Ok(("unknown", 0));
        }
        return Ok(("zero_quantity", 0));
    }

    if qty > desired_qty {
        let Some(reduced) = set_quantity(driver, phase, desired_qty, business)? else {
            return Ok(("unknown", 0));
        };
        qty = reduced;
    }

    let probe = step(driver, phase, "Probe", business)?;
    if !completed(&probe) {
        return Ok(("unknown", 0));
    }
    if has_node(&probe, "LowMood") {
        if qty <= 1 {
            return Ok(("low_mood", 0));
        }
        loop {
            if !verified(driver, phase, "Decrease", business)? {
                return Ok(("unknown", 0));
            }
            let Some(next) = read_quantity(driver, phase, business)? else {
                return Ok(("unknown", 0));
            };
            if next == 0 || next >= qty {
                return Ok(("unknown", 0));
            }
            qty = next;
            let retry = step(driver, phase, "Probe", business)?;
            if !completed(&retry) {
                return Ok(("unknown", 0));
            }
            if has_node(&retry, "LowMood") {
                if qty <= 1 {
                    return Ok(("low_mood", 0));
                }
                continue;
            }
            if has_node(&retry, "NoOperator") || has_node(&retry, "Unavailable") {
                return Ok(("unavailable", 0));
            }
            if !has_node(&retry, "Workshop") {
                return Ok(("unknown", 0));
            }
            break;
        }
    } else if has_node(&probe, "NoOperator") || has_node(&probe, "Unavailable") {
        return Ok(("unavailable", 0));
    } else if !has_node(&probe, "Workshop") {
        return Ok(("unknown", 0));
    } else if qty < desired_qty {
        // Step up one-by-one and bail immediately if LowMood appears, matching
        // MaaCore's MaterialSynthesisTaskPlugin mood probe without wasting clicks.
        for _ in 0..99 {
            if qty >= desired_qty {
                break;
            }
            if !verified(driver, phase, "Increase", business)? {
                return Ok(("unknown", 0));
            }
            let Some(next) = read_quantity(driver, phase, business)? else {
                return Ok(("unknown", 0));
            };
            if next <= qty {
                break;
            }
            if next > desired_qty {
                return Ok(("unknown", 0));
            }
            qty = next;
            let check = step(driver, phase, "Probe", business)?;
            if !completed(&check) {
                return Ok(("unknown", 0));
            }
            if has_node(&check, "LowMood") {
                if qty <= 1 {
                    return Ok(("low_mood", 0));
                }
                if !verified(driver, phase, "Decrease", business)? {
                    return Ok(("unknown", 0));
                }
                let Some(backed) = read_quantity(driver, phase, business)? else {
                    return Ok(("unknown", 0));
                };
                if backed == 0 || backed >= qty {
                    return Ok(("unknown", 0));
                }
                qty = backed;
                break;
            }
            if has_node(&check, "NoOperator") || has_node(&check, "Unavailable") {
                return Ok(("unavailable", 0));
            }
            if !has_node(&check, "Workshop") {
                return Ok(("unknown", 0));
            }
        }
    }

    let observation = driver.perform(
        Task::custom(&format!("{}@Start", phase.navigation)),
        business,
        TaskGoal::Craft {
            operator: operator.into(),
            item_id: item_id.into(),
            quantity: qty,
        },
    )?;
    Ok(
        if driver
            .reducer
            .result_for_task(observation.registration.task_id)
            .is_some_and(|result| result.status == crate::BusinessStatus::Succeeded)
        {
            ("completed", qty)
        } else {
            ("unknown", 0)
        },
    )
}

fn station_and_enter_workshop(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    files: &BTreeMap<String, PathBuf>,
    attachment_ref: &str,
    business: &str,
) -> Result<bool> {
    let filename = attachment_ref
        .strip_prefix("@file:")
        .and_then(|key| files.get(key))
        .ok_or_else(|| invalid("processing operator attachment not admitted"))?;
    let selected = driver.perform(
        Task::processing_infrast(filename),
        business,
        TaskGoal::Ordinary,
    )?;
    if !completed(&selected) {
        return Err(invalid("processing operator selection unverified"));
    }
    if selected.extras.iter().any(|e| {
        matches!(
            e.what.as_str(),
            "CustomInfrastRoomKeptUnchanged" | "CustomInfrastRoomGroupsMatchFailed"
        )
    }) {
        return Ok(false);
    }
    if !selected
        .extras
        .iter()
        .any(|e| e.what == "InfrastConfirmButton")
    {
        return Err(invalid("processing operator confirmation absent"));
    }
    for node in ["EnterBase", "Open", "Workshop"] {
        if !verified(driver, phase, node, business)? {
            return Err(invalid("processing workshop navigation unverified"));
        }
    }
    Ok(true)
}

fn read_deer_causality(driver: &Driver<'_>) -> Result<Option<u8>> {
    for attempt in 0..3 {
        let bytes = driver.image_png()?;
        let image = png::decode(&bytes)?;
        if let Some(value) = causality::read_causality(&image)? {
            return Ok(Some(value));
        }
        if attempt < 2 {
            driver.delay(Duration::from_millis(500))?;
        }
    }
    Ok(None)
}

fn apply_target_craft(stock: &mut BTreeMap<String, u64>, recipe: &Recipe, qty: u64) -> Result<()> {
    let output = stock.entry(recipe.item_id.clone()).or_default();
    *output = output
        .checked_add(qty)
        .ok_or_else(|| invalid("output overflow"))?;
    for (item, count) in &recipe.costs {
        let consumed = count
            .checked_mul(qty)
            .ok_or_else(|| invalid("ingredient cost overflow"))?;
        let value = stock
            .get_mut(item)
            .ok_or_else(|| invalid("ingredient unknown"))?;
        *value = value
            .checked_sub(consumed)
            .ok_or_else(|| invalid("ingredient underflow"))?;
    }
    Ok(())
}

fn apply_padding_craft(
    stock: &mut BTreeMap<String, u64>,
    recipe: &PaddingRecipe,
    qty: u64,
) -> Result<()> {
    let produced = recipe
        .output_count
        .checked_mul(qty)
        .ok_or_else(|| invalid("padding output overflow"))?;
    let consumed = recipe
        .ingredient_count
        .checked_mul(qty)
        .ok_or_else(|| invalid("padding ingredient overflow"))?;
    let output = stock.entry(recipe.item_id.clone()).or_default();
    *output = output
        .checked_add(produced)
        .ok_or_else(|| invalid("output overflow"))?;
    let input = stock
        .get_mut(&recipe.ingredient_id)
        .ok_or_else(|| invalid("padding ingredient unknown"))?;
    *input = input
        .checked_sub(consumed)
        .ok_or_else(|| invalid("padding ingredient underflow"))?;
    if recipe.gold_cost > 0 {
        let gold = recipe
            .gold_cost
            .checked_mul(qty)
            .ok_or_else(|| invalid("padding LMD overflow"))?;
        let lmd = stock
            .get_mut("4001")
            .ok_or_else(|| invalid("padding LMD unknown"))?;
        *lmd = lmd
            .checked_sub(gold)
            .ok_or_else(|| invalid("padding LMD underflow"))?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute_nine_colored_deer(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    deer: &NineColoredDeerPlan,
    files: &BTreeMap<String, PathBuf>,
    business: &str,
    stock: &mut BTreeMap<String, u64>,
    blocked: &mut BTreeSet<String>,
    results: &mut Vec<CraftResult>,
    crafted: &mut u64,
) -> Result<()> {
    driver.check()?;
    let mut crit_recipes: Vec<_> = phase
        .recipes
        .iter()
        .filter(|r| !blocked.contains(&r.item_id))
        .cloned()
        .collect();
    let mut active_padding: Vec<usize> = (0..deer.padding_recipes.len()).collect();

    let has_padding = active_padding
        .iter()
        .any(|&idx| max_padding_crafts(&deer.padding_recipes[idx], stock) > 0);
    let has_crit = next_crit_recipe(&crit_recipes, &deer.crit_items, stock).is_some();
    if !has_padding && !has_crit {
        results.push(CraftResult {
            operator: NINE_COLORED_DEER.into(),
            item_id: None,
            outcome: "no_eligible_recipe".into(),
            quantity: None,
        });
        return Ok(());
    }

    if !station_and_enter_workshop(driver, phase, files, &deer.filename, business)? {
        results.push(CraftResult {
            operator: NINE_COLORED_DEER.into(),
            item_id: None,
            outcome: "operator_unavailable".into(),
            quantity: None,
        });
        return Ok(());
    }

    let mut current = None;
    loop {
        driver.check()?;
        let Some(causality) = read_deer_causality(driver)? else {
            results.push(CraftResult {
                operator: NINE_COLORED_DEER.into(),
                item_id: None,
                outcome: "causality_unreadable".into(),
                quantity: None,
            });
            break;
        };
        let gap = DEER_CAUSALITY_THRESHOLD.saturating_sub(u64::from(causality));
        if (1..=4).contains(&gap) {
            let Some(recipe) = next_crit_recipe(&crit_recipes, &deer.crit_items, stock).cloned()
            else {
                results.push(CraftResult {
                    operator: NINE_COLORED_DEER.into(),
                    item_id: None,
                    outcome: "no_crit_target".into(),
                    quantity: None,
                });
                break;
            };
            let pos = phase
                .recipes
                .iter()
                .position(|r| r.item_id == recipe.item_id)
                .ok_or_else(|| invalid("recipe identity"))?;
            *crafted += 1;
            if *crafted > 10000 {
                return Err(invalid("craft iteration budget"));
            }
            let (outcome, qty) = craft_with_quantity(
                driver,
                phase,
                SelectedRecipe::Target(pos),
                WorkshopTab::Evolve,
                &recipe.item_id,
                1,
                &mut current,
                business,
                NINE_COLORED_DEER,
            )?;
            results.push(CraftResult {
                operator: NINE_COLORED_DEER.into(),
                item_id: Some(recipe.item_id.clone()),
                outcome: outcome.into(),
                quantity: (qty > 0).then_some(qty),
            });
            match outcome {
                "low_mood" => break,
                "zero_quantity" => crit_recipes.retain(|r| r.item_id != recipe.item_id),
                "unavailable" | "locked" => {
                    blocked.insert(recipe.item_id.clone());
                    crit_recipes.retain(|r| r.item_id != recipe.item_id);
                }
                "completed" => apply_target_craft(stock, &recipe, qty)?,
                _ => return Err(invalid("craft receipt unverified; recovery required")),
            }
        } else {
            let next_pad = active_padding.iter().copied().find_map(|idx| {
                let recipe = &deer.padding_recipes[idx];
                let max_stock = max_padding_crafts(recipe, stock);
                (max_stock > 0).then_some((idx, recipe, max_stock))
            });
            let Some((pad_idx, pad_recipe, max_by_stock)) = next_pad else {
                results.push(CraftResult {
                    operator: NINE_COLORED_DEER.into(),
                    item_id: None,
                    outcome: "no_padding_material".into(),
                    quantity: None,
                });
                break;
            };
            let batch = padding_batch_size(causality, pad_recipe.mood_cost, max_by_stock);
            if batch == 0 {
                break;
            }
            *crafted += 1;
            if *crafted > 10000 {
                return Err(invalid("craft iteration budget"));
            }
            let (outcome, qty) = craft_with_quantity(
                driver,
                phase,
                SelectedRecipe::Padding(pad_idx),
                pad_recipe.tab,
                &pad_recipe.item_id,
                batch,
                &mut current,
                business,
                NINE_COLORED_DEER,
            )?;
            results.push(CraftResult {
                operator: NINE_COLORED_DEER.into(),
                item_id: Some(pad_recipe.item_id.clone()),
                outcome: outcome.into(),
                quantity: (qty > 0).then_some(qty),
            });
            match outcome {
                "low_mood" => break,
                "zero_quantity" | "unavailable" | "locked" => {
                    active_padding.retain(|&idx| idx != pad_idx);
                }
                "completed" => apply_padding_craft(stock, pad_recipe, qty)?,
                _ => return Err(invalid("craft receipt unverified; recovery required")),
            }
        }
    }
    Ok(())
}

pub fn execute(
    driver: &mut Driver<'_>,
    phase: &ProcessingPhase,
    files: &BTreeMap<String, PathBuf>,
    business: &str,
) -> Result<ProcessingReport> {
    let has_deer = phase
        .nine_colored_deer
        .as_ref()
        .is_some_and(|deer| !deer.padding_recipes.is_empty());
    if !has_deer && (phase.recipes.is_empty() || phase.operators.is_empty()) {
        return Ok(ProcessingReport {
            stock: phase.stock.clone(),
            results: vec![],
        });
    }
    let mut stock = phase.stock.clone();
    let mut results = vec![];
    let mut blocked = BTreeSet::new();
    let mut crafted = 0u64;

    if let Some(deer) = phase
        .nine_colored_deer
        .as_ref()
        .filter(|d| !d.padding_recipes.is_empty())
    {
        execute_nine_colored_deer(
            driver,
            phase,
            deer,
            files,
            business,
            &mut stock,
            &mut blocked,
            &mut results,
            &mut crafted,
        )?;
    }

    for operator in &phase.operators {
        driver.check()?;
        let mut recipes: Vec<_> = phase
            .recipes
            .iter()
            .filter(|r| {
                !blocked.contains(&r.item_id) && operator.allowed_items.contains(&r.item_id)
            })
            .cloned()
            .collect();
        if next_recipe(&recipes, &stock).is_none() {
            results.push(CraftResult {
                operator: operator.name.clone(),
                item_id: None,
                outcome: "no_allowed_deficit".into(),
                quantity: None,
            });
            continue;
        }
        if !station_and_enter_workshop(driver, phase, files, &operator.filename, business)? {
            results.push(CraftResult {
                operator: operator.name.clone(),
                item_id: None,
                outcome: "operator_unavailable".into(),
                quantity: None,
            });
            continue;
        }
        let mut current = None;
        while let Some(recipe) = next_recipe(&recipes, &stock).cloned() {
            let desired = max_target_crafts(&recipe, &stock);
            if desired == 0 {
                break;
            }
            let pos = phase
                .recipes
                .iter()
                .position(|r| r.item_id == recipe.item_id)
                .ok_or_else(|| invalid("recipe identity"))?;
            crafted += 1;
            if crafted > 10000 {
                return Err(invalid("craft iteration budget"));
            }
            let (outcome, qty) = craft_with_quantity(
                driver,
                phase,
                SelectedRecipe::Target(pos),
                WorkshopTab::Evolve,
                &recipe.item_id,
                desired,
                &mut current,
                business,
                &operator.name,
            )?;
            results.push(CraftResult {
                operator: operator.name.clone(),
                item_id: Some(recipe.item_id.clone()),
                outcome: outcome.into(),
                quantity: (qty > 0).then_some(qty),
            });
            match outcome {
                "low_mood" => break,
                "zero_quantity" => recipes.retain(|r| r.item_id != recipe.item_id),
                "unavailable" | "locked" => {
                    blocked.insert(recipe.item_id.clone());
                    recipes.retain(|r| r.item_id != recipe.item_id);
                }
                "completed" => apply_target_craft(&mut stock, &recipe, qty)?,
                _ => return Err(invalid("craft receipt unverified; recovery required")),
            }
        }
    }
    Ok(ProcessingReport { stock, results })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_target_crafts_respects_deficit_costs_and_ui_cap() {
        let recipe = Recipe {
            item_id: "30074".into(),
            name: "炽合金块".into(),
            target: 20,
            tier: planner_planning::processing::Tier::T4,
            formula_id: "1".into(),
            costs: BTreeMap::from([
                ("30073".into(), 2),
                ("30083".into(), 1),
                ("4001".into(), 300),
            ]),
        };
        // Limited by deficit (20 - 14 = 6).
        let stock = BTreeMap::from([
            ("30074".into(), 14),
            ("30073".into(), 50),
            ("30083".into(), 50),
            ("4001".into(), 10000),
        ]);
        assert_eq!(max_target_crafts(&recipe, &stock), 6);

        // Limited by tightest ingredient (30073: 7 / 2 = 3).
        let tight = BTreeMap::from([
            ("30074".into(), 0),
            ("30073".into(), 7),
            ("30083".into(), 50),
            ("4001".into(), 10000),
        ]);
        assert_eq!(max_target_crafts(&recipe, &tight), 3);

        // Limited by LMD (700 / 300 = 2).
        let low_lmd = BTreeMap::from([
            ("30074".into(), 0),
            ("30073".into(), 50),
            ("30083".into(), 50),
            ("4001".into(), 700),
        ]);
        assert_eq!(max_target_crafts(&recipe, &low_lmd), 2);

        // Capped at Arknights UI maximum (99).
        let huge = Recipe {
            target: 200,
            ..recipe.clone()
        };
        let rich = BTreeMap::from([
            ("30073".into(), 500),
            ("30083".into(), 500),
            ("4001".into(), 100000),
        ]);
        assert_eq!(max_target_crafts(&huge, &rich), 99);

        // Already at or above target -> 0.
        let satisfied = BTreeMap::from([
            ("30074".into(), 20),
            ("30073".into(), 50),
            ("30083".into(), 50),
            ("4001".into(), 10000),
        ]);
        assert_eq!(max_target_crafts(&recipe, &satisfied), 0);
    }

    #[test]
    fn padding_batch_size_never_crosses_forty_and_stops_in_crit_window() {
        // Fresh 0/40: capped by max mood (24) for 1-mood recipe and stays < 40.
        assert_eq!(padding_batch_size(0, 1, 100), 24);
        assert_eq!(padding_batch_size(0, 2, 100), 12);
        // Boundary around 35/40 (gap = 5): crafts land at 39/40 (< 40).
        assert_eq!(padding_batch_size(35, 1, 100), 4);
        assert_eq!(padding_batch_size(35, 2, 100), 2);
        assert_eq!(padding_batch_size(35, 4, 100), 1);
        // 34/40 with 2-mood -> 2 crafts -> 38/40; 32/40 with 4-mood -> 1 craft -> 36/40.
        assert_eq!(padding_batch_size(34, 2, 100), 2);
        assert_eq!(padding_batch_size(32, 4, 100), 1);
        // Respects stock floor cap.
        assert_eq!(padding_batch_size(30, 1, 3), 3);
        // Crit window (36..=39): never pad!
        for causality in 36..=40 {
            assert_eq!(padding_batch_size(causality, 1, 100), 0);
        }
    }

    #[cfg(windows)]
    mod windows_e2e {
        use super::*;
        use crate::resources::{AdmittedPlan, ResourceLayout, materialize};
        use image::{GenericImage, ImageBuffer, Luma};
        use planner_planning::{
            daily::DailyPlan,
            processing::{ProcessingPhase, Recipe, Tier, processing_nodes},
        };
        use planner_runtime::{
            cancellation::Cancellation,
            core::{CallbackSink, CoreApi, RunSpec, Task},
            mumu::SessionProbe,
        };
        use serde_json::json;
        use std::{
            collections::VecDeque,
            path::Path,
            sync::{Arc, Mutex},
        };

        struct OkSession;
        impl SessionProbe for OkSession {
            fn check(&self, _root: &Path, _index: u32) -> planner_runtime::Result<()> {
                Ok(())
            }
        }

        fn screen_with_counter(crop_bytes: &[u8]) -> Vec<u8> {
            let crop = png::decode(crop_bytes).unwrap().to_luma8();
            let mut screen = ImageBuffer::from_pixel(1920, 1080, Luma([0]));
            screen.copy_from(&crop, 95, 290).unwrap();
            png::encode(&image::DynamicImage::ImageLuma8(screen)).unwrap()
        }

        struct FakeDeerCore {
            sink: Option<Arc<CallbackSink>>,
            next_id: i32,
            pending: Option<(i32, Task)>,
            screens: Mutex<VecDeque<Vec<u8>>>,
            quantity: u64,
            probe_low_mood_after: usize,
            starts: usize,
            tabs_clicked: Vec<String>,
        }

        impl FakeDeerCore {
            fn emit(&self, msg: i32, payload: serde_json::Value) {
                self.sink
                    .as_ref()
                    .unwrap()
                    .consume(msg, payload.to_string().as_bytes())
                    .unwrap();
            }

            fn emit_node(
                &self,
                id: i32,
                chain: &str,
                prefix: &str,
                node: &str,
                result: Option<serde_json::Value>,
            ) {
                let mut details = json!({"task": format!("{prefix}@{node}")});
                if let Some(res) = result {
                    details["result"] = res;
                }
                self.emit(
                    20002,
                    json!({"taskid": id, "taskchain": chain, "subtask": "ProcessTask", "details": details}),
                );
            }
        }

        impl CoreApi for FakeDeerCore {
            fn version(&self) -> planner_runtime::Result<String> {
                Ok("v6.23.3".into())
            }
            fn prepare(
                &mut self,
                _spec: &RunSpec,
                sink: Arc<CallbackSink>,
            ) -> planner_runtime::Result<()> {
                self.sink = Some(sink);
                Ok(())
            }
            fn connect(&mut self, _spec: &RunSpec) -> planner_runtime::Result<()> {
                self.emit(
                    2,
                    json!({"what": "FastestWayToScreencap", "details": {"method": "MumuExtras"}}),
                );
                Ok(())
            }
            fn append(&mut self, task: &Task) -> planner_runtime::Result<i32> {
                let id = self.next_id;
                self.next_id += 1;
                self.pending = Some((id, task.clone()));
                Ok(id)
            }
            fn start(&mut self) -> planner_runtime::Result<()> {
                let (id, task) = self.pending.take().unwrap();
                let chain = task.name.as_str();
                self.emit(10001, json!({"taskid": id, "taskchain": chain}));
                if chain == "Infrast" {
                    self.emit(
                        20003,
                        json!({"taskid": id, "taskchain": chain, "what": "InfrastConfirmButton", "details": {}}),
                    );
                    self.emit(10002, json!({"taskid": id, "taskchain": chain}));
                    return Ok(());
                }
                let entry = task.params["task_names"][0].as_str().unwrap().to_string();
                let (prefix, leaf) = entry.rsplit_once('@').unwrap();
                match leaf {
                    "SkillSummaries" | "BuildingMaterials" | "Chips" => {
                        self.tabs_clicked.push(leaf.into());
                        self.emit_node(id, chain, prefix, leaf, None);
                    }
                    "RecipeList" => {
                        self.tabs_clicked.push("EliteMaterials".into());
                        self.emit_node(id, chain, prefix, "RecipeList", None);
                        self.emit_node(id, chain, prefix, "EliteMaterials", None);
                    }
                    "PadFindRecipe0" => {
                        self.quantity = 1;
                        self.emit_node(id, chain, prefix, "PadFindRecipe0", None);
                        self.emit_node(id, chain, prefix, "PadRecipe0", None);
                    }
                    "FindRecipe0" => {
                        self.quantity = 1;
                        self.emit_node(id, chain, prefix, "FindRecipe0", None);
                        self.emit_node(id, chain, prefix, "Recipe0", None);
                    }
                    "Increase" => {
                        self.quantity += 1;
                        self.emit_node(id, chain, prefix, "Increase", None);
                    }
                    "Decrease" => {
                        self.quantity = self.quantity.saturating_sub(1);
                        self.emit_node(id, chain, prefix, "Decrease", None);
                    }
                    "Quantity" => {
                        self.emit_node(
                            id,
                            chain,
                            prefix,
                            "Quantity",
                            Some(json!({"text": self.quantity.to_string()})),
                        );
                    }
                    "Probe" => {
                        self.emit_node(id, chain, prefix, "Probe", None);
                        if self.starts >= self.probe_low_mood_after {
                            self.emit_node(id, chain, prefix, "LowMood", None);
                        } else {
                            self.emit_node(id, chain, prefix, "Workshop", None);
                        }
                    }
                    "Start" => {
                        self.starts += 1;
                        self.quantity = 1;
                        self.emit_node(id, chain, prefix, "Start", None);
                        self.emit_node(id, chain, prefix, "Obtain", None);
                        self.emit_node(id, chain, prefix, "Workshop", None);
                    }
                    _ => self.emit_node(id, chain, prefix, leaf, None),
                }
                self.emit(10002, json!({"taskid": id, "taskchain": chain}));
                Ok(())
            }
            fn running(&self) -> planner_runtime::Result<bool> {
                Ok(false)
            }
            fn stop(&mut self) -> planner_runtime::Result<()> {
                Ok(())
            }
            fn load_resource(&mut self, _path: &Path) -> planner_runtime::Result<()> {
                Ok(())
            }
            fn image_png(&self, _limit: usize) -> planner_runtime::Result<Vec<u8>> {
                Ok(self.screens.lock().unwrap().pop_front().unwrap())
            }
        }

        #[test]
        fn nine_colored_deer_pads_to_floor_crits_purple_target_and_stops_on_low_mood() {
            let dir = tempfile::tempdir().unwrap();
            let core_dir = dir.path().join("core");
            let base_res = core_dir.join("base-res");
            let items_dir = base_res.join("template/items");
            std::fs::create_dir_all(&items_dir).unwrap();
            let icon = png::encode(&image::DynamicImage::ImageRgb8(ImageBuffer::from_pixel(
                10,
                10,
                image::Rgb([128, 128, 128]),
            )))
            .unwrap();
            for id in ["purple", "3302"] {
                std::fs::write(items_dir.join(format!("{id}.png")), &icon).unwrap();
            }
            let lib = core_dir.join("MaaCore.dll");
            std::fs::write(&lib, b"stub").unwrap();
            let attempts_dir = dir.path().join("attempts");
            std::fs::create_dir_all(&attempts_dir).unwrap();
            let layout = ResourceLayout {
                core_library: lib.clone(),
                base_resource: base_res.clone(),
                navigation_root: core_dir,
                client_type: "Official".into(),
            };
            let phase = ProcessingPhase {
                catalog_commit: "a".repeat(40),
                recipes: vec![Recipe {
                    item_id: "purple".into(),
                    name: "紫料".into(),
                    target: 5,
                    tier: Tier::T4,
                    formula_id: "p".into(),
                    costs: BTreeMap::from([("raw".into(), 3), ("4001".into(), 100)]),
                }],
                stock: BTreeMap::from([
                    ("4001".into(), 1000),
                    ("3301".into(), 109),
                    ("3302".into(), 0),
                    ("raw".into(), 6),
                    // Already above regular-operator target(5); nine-colored deer must still crit it.
                    ("purple".into(), 25),
                ]),
                before_task: 0,
                navigation: "Planner@Processing0".into(),
                operators: vec![],
                nine_colored_deer: Some(NineColoredDeerPlan {
                    filename: "@file:processing-0-deer.json".into(),
                    crit_items: vec!["purple".into()],
                    padding_recipes: vec![PaddingRecipe {
                        item_id: "3302".into(),
                        name: "技巧概要·卷2".into(),
                        output_count: 1,
                        formula_id: "37".into(),
                        tab: WorkshopTab::Skill,
                        mood_cost: 1,
                        ingredient_id: "3301".into(),
                        ingredient_name: "技巧概要·卷1".into(),
                        ingredient_count: 3,
                        min_ingredient_stock: 100,
                        gold_cost: 0,
                    }],
                }),
            };
            let plan = DailyPlan {
                normal_zone_completions: vec![],
                businesses: vec![],
                diagnostics: vec![],
                activity_scope: vec![],
                tasks: vec![planner_planning::daily::CoreTask {
                    business_id: "award".into(),
                    name: "Award".into(),
                    task_type: "Award".into(),
                    params: BTreeMap::new(),
                }],
                options: Default::default(),
                core: Default::default(),
                client_type: Some("Official".into()),
                attachments: BTreeMap::from([(
                    "processing-0-deer.json".into(),
                    planner_planning::daily::Attachment::Json(json!({"plans":[]})),
                )]),
                resource_tasks: processing_nodes(&phase).unwrap(),
                resource_images: BTreeMap::new(),
                decisions: vec![],
                farming: vec![],
                farming_continuations: BTreeMap::new(),
                processing: vec![phase.clone()],
                sss: vec![],
                orundum: None,
                processing_preparation_failed: false,
                failures: vec![],
                evidence_required: vec![],
                annihilation: None,
                annihilation_rescue: None,
                clearance: None,
                shops: vec![],
                shop_contexts: vec![],
                shop_medicine: BTreeMap::new(),
            };
            let admitted = AdmittedPlan::freeze(plan).unwrap();
            let prepared = materialize(&admitted, &attempts_dir, "deer-e2e", &layout).unwrap();
            let work_dir = dir.path().join("work");
            std::fs::create_dir_all(&work_dir).unwrap();
            let spec = prepared
                .apply_to(&RunSpec {
                    attempt_id: "deer-attempt".into(),
                    library: lib,
                    expected_core_version: "v6.23.3".into(),
                    resources: vec![base_res],
                    work_dir,
                    callbacks: dir.path().join("callbacks.jsonl"),
                    transport: planner_runtime::device::CoreTransport::mumu12(dir.path(), 0),
                    adb: dir.path().join("adb"),
                    address: "127.0.0.1:16384".into(),
                    touch_mode: "maatouch".into(),
                    client_type: "Official".into(),
                    tasks: vec![Task::new("Award", json!({}))],
                    core: Default::default(),
                    ocr: None,
                    instance_options: BTreeMap::new(),
                    execution_timeout_seconds: 30,
                })
                .unwrap();
            let cancel = Cancellation::new();
            let mut api = FakeDeerCore {
                sink: None,
                next_id: 1,
                pending: None,
                screens: Mutex::new(VecDeque::from([
                    screen_with_counter(include_bytes!("../tests/fixtures/deer_causality_1.png")),
                    screen_with_counter(include_bytes!("../tests/fixtures/deer_causality_37.png")),
                    screen_with_counter(include_bytes!("../tests/fixtures/deer_causality_37.png")),
                ])),
                quantity: 1,
                probe_low_mood_after: 2,
                starts: 0,
                tabs_clicked: vec![],
            };

            let mut driver =
                Driver::connect(&mut api, &spec, &prepared, &OkSession, &cancel).unwrap();
            let report = execute(&mut driver, &phase, &prepared.files, "task:0").unwrap();
            let (_run_report, reducer) = driver
                .finish(planner_runtime::core::TransportOutcome::ChainsCompleted)
                .unwrap();

            assert_eq!(report.results.len(), 3);
            assert_eq!(report.results[0].item_id.as_deref(), Some("3302"));
            assert_eq!(report.results[0].outcome, "completed");
            assert_eq!(report.results[0].quantity, Some(3));
            assert_eq!(report.results[1].item_id.as_deref(), Some("purple"));
            assert_eq!(report.results[1].outcome, "completed");
            assert_eq!(report.results[1].quantity, Some(1));
            assert_eq!(report.results[2].item_id.as_deref(), Some("purple"));
            assert_eq!(report.results[2].outcome, "low_mood");
            assert_eq!(report.stock["3301"], 100);
            assert_eq!(report.stock["3302"], 3);
            assert_eq!(report.stock["purple"], 26);
            assert_eq!(report.stock["raw"], 3);
            assert_eq!(report.stock["4001"], 900);
            assert_eq!(api.tabs_clicked, vec!["SkillSummaries", "EliteMaterials"]);

            let outcome = reducer.finish(
                "deer-attempt",
                crate::ExecutionStatus::Finished,
                None,
                vec![],
            );
            let processed: Vec<_> = outcome
                .ledger
                .iter()
                .filter_map(|e| match e {
                    crate::LedgerEvent::Processed {
                        operator,
                        item_id,
                        quantity,
                        ..
                    } => Some((operator.as_str(), item_id.as_str(), *quantity)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                processed,
                vec![("九色鹿", "3302", 3), ("九色鹿", "purple", 1)]
            );
        }
    }
}
