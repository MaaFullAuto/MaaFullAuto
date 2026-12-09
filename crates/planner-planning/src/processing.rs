use crate::{
    Inventory, Result, array, copilot::OperatorRoster, graph_assets, invalid, number, object,
    private_graph, text,
};
use planner_core::config::{
    InventoryConfig, NINE_COLORED_DEER, NineColoredDeer, OrderedStringListMap, StockTarget,
    parse_processing_operator,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const MOOD_AP_UNIT: i64 = 360_000;
/// Hardcoded Nine-Colored Deer padding buffers above configured skill-summary reserves.
pub const DEER_SKILL1_BUFFER: u64 = 20;
pub const DEER_SKILL2_BUFFER: u64 = 50;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkshopTab {
    Building,
    #[default]
    Evolve,
    Skill,
    Asc,
}
impl WorkshopTab {
    pub fn node_name(self) -> &'static str {
        match self {
            Self::Building => "BuildingMaterials",
            Self::Evolve => "EliteMaterials",
            Self::Skill => "SkillSummaries",
            Self::Asc => "Chips",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tier {
    T4,
    T5,
}
impl Tier {
    fn key(self) -> &'static str {
        match self {
            Self::T4 => "T4",
            Self::T5 => "T5",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipe {
    pub item_id: String,
    pub name: String,
    pub target: u64,
    pub tier: Tier,
    pub formula_id: String,
    pub costs: BTreeMap<String, u64>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaddingRecipe {
    pub item_id: String,
    pub name: String,
    pub output_count: u64,
    pub formula_id: String,
    pub tab: WorkshopTab,
    pub mood_cost: u64,
    pub ingredient_id: String,
    pub ingredient_name: String,
    pub ingredient_count: u64,
    pub min_ingredient_stock: u64,
    pub gold_cost: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NineColoredDeerPlan {
    pub filename: String,
    pub padding_recipes: Vec<PaddingRecipe>,
    #[serde(default)]
    pub crit_items: Vec<String>,
}

fn valid_item_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn parse_mood_cost(formula: &Value) -> Result<u64> {
    let ap = number(formula, "apCost")?;
    if ap <= 0 || ap % MOOD_AP_UNIT != 0 {
        return Err(invalid("invalid workshop formula apCost"));
    }
    u64::try_from(ap / MOOD_AP_UNIT).map_err(|_| invalid("workshop formula mood cost overflow"))
}

/// Compute the minimum ingredient stock Nine-Colored Deer must preserve when padding.
/// Skill summary T1/T2 carry hardcoded buffers (+20 / +50); all other items use their
/// configured `[inventory]` reserve directly (`+inf` disables padding with that item).
pub fn padding_min_stock(
    inventory: &InventoryConfig,
    ingredient_id: &str,
    ingredient_name: &str,
    tier: Option<&str>,
) -> StockTarget {
    match ingredient_id {
        "3301" => {
            StockTarget::Count(inventory.skill_summaries[0].saturating_add(DEER_SKILL1_BUFFER))
        }
        "3302" => {
            StockTarget::Count(inventory.skill_summaries[1].saturating_add(DEER_SKILL2_BUFFER))
        }
        "3303" => StockTarget::Count(inventory.skill_summaries[2]),
        "3112" => StockTarget::Count(inventory.carbons[0]),
        "3113" => StockTarget::Count(inventory.carbons[1]),
        "3114" => StockTarget::Count(inventory.carbons[2]),
        _ => inventory.material_target(ingredient_id, Some(ingredient_name), tier),
    }
}

/// Resolve each configured Nine-Colored Deer padding ingredient (in config order,
/// supporting `"T1"` / `"T2"` tier shorthands) to a single unambiguous workshop formula
/// with `mood_cost <= 4`. Ingredients whose `[inventory]` target is `+inf` are skipped.
pub fn padding_recipes(
    catalog: &Value,
    deer: &NineColoredDeer,
    inventory: &InventoryConfig,
) -> Result<Vec<PaddingRecipe>> {
    let items = object(&catalog["item_table"]["items"])?;
    let formulas = object(&catalog["building_data"]["workshopFormulas"])?;
    let mut output_counts = BTreeMap::<String, usize>::new();
    for f in formulas.values() {
        if let Some(id) = f.get("itemId").and_then(Value::as_str) {
            *output_counts.entry(id.to_string()).or_default() += 1;
        }
    }

    struct Candidate {
        sort_id: i64,
        recipe: PaddingRecipe,
    }
    let mut by_ingredient = BTreeMap::<String, Vec<Candidate>>::new();
    let mut by_tier = BTreeMap::<&'static str, Vec<(i64, String)>>::new();
    for f in formulas.values() {
        let tab = match f.get("formulaType").and_then(Value::as_str) {
            Some("F_BUILDING") => WorkshopTab::Building,
            Some("F_EVOLVE") => WorkshopTab::Evolve,
            Some("F_SKILL") => WorkshopTab::Skill,
            Some("F_ASC") => WorkshopTab::Asc,
            _ => continue,
        };
        let out_id = text(f, "itemId")?;
        if output_counts.get(&out_id).copied().unwrap_or(0) != 1 {
            // Skip multi-formula outputs like 家具零件 that share one display name in UI.
            continue;
        }
        let Some(out_item) = items.get(&out_id) else {
            continue;
        };
        if tab == WorkshopTab::Evolve
            && matches!(
                out_item.get("rarity").and_then(Value::as_str),
                Some("TIER_4" | "TIER_5")
            )
        {
            // Purple/gold elite materials are target/crit outputs, not padding recipes.
            continue;
        }
        let costs = array(f, "costs")?;
        let mut merged_costs = BTreeMap::<String, u64>::new();
        for cost in costs {
            let cid = text(cost, "id")?;
            let count = number(cost, "count")?;
            if count <= 0 {
                return Err(invalid("formula ingredient count"));
            }
            let entry = merged_costs.entry(cid).or_default();
            *entry = entry
                .checked_add(count as u64)
                .ok_or_else(|| invalid("formula cost overflow"))?;
        }
        if merged_costs.len() != 1 {
            continue;
        }
        let (ingredient_id, ingredient_count) = merged_costs.into_iter().next().unwrap();
        let Some(ingredient_item) = items.get(&ingredient_id) else {
            continue;
        };
        let ingredient_name = text(ingredient_item, "name")?;
        let out_name = text(out_item, "name")?;
        let output_count = number(f, "count")?;
        let gold_cost = number(f, "goldCost")?;
        if output_count <= 0 || gold_cost < 0 {
            return Err(invalid("formula quantity or LMD cost"));
        }
        let mood_cost = parse_mood_cost(f)?;
        if mood_cost == 0 || mood_cost > 4 {
            continue;
        }
        let formula_id = text(f, "formulaId")?;
        if !valid_item_id(&out_id)
            || !valid_item_id(&ingredient_id)
            || out_name.is_empty()
            || ingredient_name.is_empty()
            || formula_id.is_empty()
        {
            return Err(invalid("invalid processing output identity"));
        }
        let sort_id = f.get("sortId").and_then(Value::as_i64).unwrap_or(0);
        if let Some(tier) = crate::catalog::material_tier_key(&ingredient_id, Some(ingredient_item))
            && matches!(tier, "T1" | "T2")
        {
            by_tier
                .entry(tier)
                .or_default()
                .push((sort_id, ingredient_name.clone()));
        }
        by_ingredient
            .entry(ingredient_name.clone())
            .or_default()
            .push(Candidate {
                sort_id,
                recipe: PaddingRecipe {
                    item_id: out_id,
                    name: out_name,
                    output_count: output_count as u64,
                    formula_id,
                    tab,
                    mood_cost,
                    ingredient_id,
                    ingredient_name,
                    ingredient_count,
                    min_ingredient_stock: 0,
                    gold_cost: gold_cost as u64,
                },
            });
    }
    for entries in by_tier.values_mut() {
        entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    }

    let mut selected = Vec::new();
    let mut seen_ingredients = BTreeSet::new();
    for token in &deer.padding_materials {
        let names: Vec<String> = match token.as_str() {
            "T1" | "T2" => {
                let Some(entries) = by_tier.get(token.as_str()) else {
                    return Err(invalid(format!(
                        "unknown or unsupported nine-colored deer padding tier: {token}"
                    )));
                };
                entries.iter().map(|(_, name)| name.clone()).collect()
            }
            _ => vec![token.clone()],
        };
        for ingredient_name in names {
            let Some(candidates) = by_ingredient.get_mut(&ingredient_name) else {
                return Err(invalid(format!(
                    "unknown or unsupported nine-colored deer padding material: {ingredient_name}"
                )));
            };
            candidates.sort_by_key(|c| (c.recipe.gold_cost > 0, c.recipe.gold_cost, c.sort_id));
            let mut recipe = candidates[0].recipe.clone();
            if !seen_ingredients.insert(recipe.ingredient_id.clone()) {
                continue;
            }
            let tier = crate::catalog::material_tier_key(
                &recipe.ingredient_id,
                items.get(&recipe.ingredient_id),
            );
            let floor = padding_min_stock(
                inventory,
                &recipe.ingredient_id,
                &recipe.ingredient_name,
                tier,
            );
            let Some(min_stock) = floor.as_finite() else {
                // `+inf` guarantees this ingredient is never consumed for padding.
                continue;
            };
            recipe.min_ingredient_stock = min_stock;
            selected.push(recipe);
        }
    }
    Ok(selected)
}

/// Maximum number of crafts allowed for a padding recipe without dropping its
/// ingredient below `min_ingredient_stock` or exceeding available LMD.
pub fn max_padding_crafts(recipe: &PaddingRecipe, stock: &BTreeMap<String, u64>) -> u64 {
    let Some(&available) = stock.get(&recipe.ingredient_id) else {
        return 0;
    };
    let by_ingredient =
        available.saturating_sub(recipe.min_ingredient_stock) / recipe.ingredient_count;
    if by_ingredient == 0 {
        return 0;
    }
    if recipe.gold_cost == 0 {
        return by_ingredient;
    }
    let lmd = stock.get("4001").copied().unwrap_or(0);
    by_ingredient.min(lmd / recipe.gold_cost)
}

/// Select the first padding recipe (in user-configured order) that can craft at
/// least 1 unit while keeping its ingredient stock >= `min_ingredient_stock`.
pub fn next_padding_recipe<'a>(
    recipes: &'a [PaddingRecipe],
    stock: &BTreeMap<String, u64>,
) -> Option<(&'a PaddingRecipe, u64)> {
    recipes.iter().find_map(|r| {
        let max_crafts = max_padding_crafts(r, stock);
        (max_crafts > 0).then_some((r, max_crafts))
    })
}

/// Select the next non-excluded T4 (`TIER_4` purple, 4-mood) recipe for Nine-Colored Deer crit.
/// Ignores regular-operator target watermarks and always picks the affordable non-excluded
/// purple material with the lowest current stock (preserving catalog `sortId` order on ties).
pub fn next_crit_recipe<'a>(
    recipes: &'a [Recipe],
    crit_items: &[String],
    stock: &BTreeMap<String, u64>,
) -> Option<&'a Recipe> {
    recipes
        .iter()
        .filter(|r| {
            r.tier == Tier::T4
                && crit_items.contains(&r.item_id)
                && r.costs
                    .iter()
                    .all(|(id, n)| stock.get(id).is_some_and(|have| have >= n))
        })
        .min_by_key(|r| stock.get(&r.item_id).copied().unwrap_or(0))
}
/// Process configured targets from lower to higher tier using each recipe's
/// direct ingredients and LMD cost.
pub fn material_recipes(catalog: &Value, inventory: &InventoryConfig) -> Result<Vec<Recipe>> {
    let items = object(&catalog["item_table"]["items"])?;
    let formulas = object(&catalog["building_data"]["workshopFormulas"])?;
    let mut formulas: Vec<_> = formulas.values().collect();
    formulas.sort_by_key(|f| f.get("sortId").and_then(Value::as_i64).unwrap_or(0));
    let mut recipes = Vec::new();
    let known_names: BTreeSet<&str> = items
        .values()
        .filter_map(|v| v.get("name").and_then(Value::as_str))
        .collect();
    if inventory.materials.keys().any(|key| {
        !matches!(key.as_str(), "T1" | "T2" | "T3" | "T4" | "T5")
            && !items.contains_key(key)
            && !known_names.contains(key.as_str())
    }) {
        return Err(invalid("unknown processing target material"));
    }
    for f in formulas {
        if f.get("formulaType").and_then(Value::as_str) != Some("F_EVOLVE") {
            continue;
        }
        let id = text(f, "itemId")?;
        let item = items
            .get(&id)
            .ok_or_else(|| invalid("formula output is absent in item table"))?;
        let tier = match item.get("rarity").and_then(Value::as_str) {
            Some("TIER_4") => Tier::T4,
            Some("TIER_5") => Tier::T5,
            _ => continue,
        };
        let name = text(item, "name")?;
        if item.get("itemType").and_then(Value::as_str) != Some("MATERIAL") {
            continue;
        }
        let target = inventory
            .material_target(&id, Some(&name), Some(tier.key()))
            .as_finite()
            .unwrap_or(0);
        let mut costs = BTreeMap::<String, u64>::new();
        for cost in array(f, "costs")? {
            let id = text(cost, "id")?;
            let n = number(cost, "count")?;
            if n <= 0 {
                return Err(invalid("formula ingredient count"));
            }
            let old = costs.entry(id).or_default();
            *old = old
                .checked_add(n as u64)
                .ok_or_else(|| invalid("formula cost overflow"))?;
        }
        let gold = number(f, "goldCost")?;
        if gold < 0 || number(f, "count")? != 1 || costs.is_empty() {
            return Err(invalid("formula quantity or LMD cost"));
        }
        if gold > 0 {
            let old = costs.entry("4001".into()).or_default();
            *old = old
                .checked_add(gold as u64)
                .ok_or_else(|| invalid("formula LMD overflow"))?;
        }
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || name.is_empty()
            || text(f, "formulaId")?.is_empty()
        {
            return Err(invalid("invalid processing output identity"));
        }
        recipes.push(Recipe {
            item_id: id,
            name,
            target,
            tier,
            formula_id: text(f, "formulaId")?,
            costs,
        });
    }
    if recipes.is_empty() {
        return Err(invalid("no applicable T4/T5 material formulas"));
    }
    recipes.sort_by_key(|r| r.tier == Tier::T5);
    validate_recipe_dependencies(&recipes)?;
    Ok(recipes)
}
pub fn validate_recipe_dependencies(recipes: &[Recipe]) -> Result<()> {
    let graph: BTreeMap<_, _> = recipes
        .iter()
        .map(|r| {
            (
                r.item_id.as_str(),
                r.costs.keys().map(String::as_str).collect::<Vec<_>>(),
            )
        })
        .collect();
    if graph.len() != recipes.len() {
        return Err(invalid("duplicate processing output"));
    }
    fn visit<'a>(
        id: &'a str,
        graph: &BTreeMap<&'a str, Vec<&'a str>>,
        visited: &mut BTreeSet<&'a str>,
        visiting: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        if visiting.contains(id) {
            return Err(invalid("cyclic processing dependencies"));
        }
        if visited.contains(id) || !graph.contains_key(id) {
            return Ok(());
        }
        visiting.insert(id);
        for cost in &graph[id] {
            visit(cost, graph, visited, visiting)?;
        }
        visiting.remove(id);
        visited.insert(id);
        Ok(())
    }
    let (mut visited, mut visiting) = (BTreeSet::new(), BTreeSet::new());
    for id in graph.keys() {
        visit(id, &graph, &mut visited, &mut visiting)?;
    }
    Ok(())
}
pub fn allowed_items(recipes: &[Recipe], tokens: Option<&[String]>) -> Result<Vec<String>> {
    let Some(tokens) = tokens else {
        return Ok(recipes.iter().map(|r| r.item_id.clone()).collect());
    };
    if tokens.iter().any(|t| {
        let name = t.strip_prefix('-').unwrap_or(t);
        !matches!(name, "T4" | "T5") && !recipes.iter().any(|r| r.name == name)
    }) {
        return Err(invalid("unknown processing strategy material"));
    }
    let positive: Vec<_> = tokens.iter().filter(|t| !t.starts_with('-')).collect();
    let negative: BTreeSet<_> = tokens.iter().filter_map(|t| t.strip_prefix('-')).collect();
    Ok(recipes
        .iter()
        .filter(|r| {
            (positive
                .iter()
                .any(|t| t.as_str() == r.name.as_str() || t.as_str() == r.tier.key())
                || (!tokens.is_empty() && positive.is_empty()))
                && !negative.contains(r.name.as_str())
                && !negative.contains(r.tier.key())
        })
        .map(|r| r.item_id.clone())
        .collect())
}
/// Maximum batch size for a regular target recipe:
/// `min(target - current_stock, max_affordable_by_ingredients_and_lmd, 99)`.
pub fn max_target_crafts(recipe: &Recipe, stock: &BTreeMap<String, u64>) -> u64 {
    let have = stock.get(&recipe.item_id).copied().unwrap_or(0);
    let deficit = recipe.target.saturating_sub(have);
    if deficit == 0 || recipe.costs.is_empty() {
        return 0;
    }
    let affordable = recipe
        .costs
        .iter()
        .map(|(id, &need)| {
            stock
                .get(id)
                .copied()
                .unwrap_or(0)
                .checked_div(need)
                .unwrap_or(u64::MAX)
        })
        .min()
        .unwrap_or(0);
    deficit.min(affordable).min(99)
}

/// Skland may omit zero balances. Only start a recipe that its snapshot can pay for.
pub fn next_recipe<'a>(recipes: &'a [Recipe], stock: &BTreeMap<String, u64>) -> Option<&'a Recipe> {
    recipes.iter().find(|r| {
        stock.get(&r.item_id).copied().unwrap_or(0) < r.target
            && r.costs
                .iter()
                .all(|(id, n)| stock.get(id).is_some_and(|stock| stock >= n))
    })
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessingOperator {
    pub name: String,
    pub filename: String,
    pub allowed_items: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcessingPhase {
    pub catalog_commit: String,
    pub recipes: Vec<Recipe>,
    pub stock: BTreeMap<String, u64>,
    pub before_task: usize,
    pub navigation: String,
    pub operators: Vec<ProcessingOperator>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nine_colored_deer: Option<NineColoredDeerPlan>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedProcessing {
    pub phase: ProcessingPhase,
    pub attachments: BTreeMap<String, Value>,
    pub resource_tasks: BTreeMap<String, Value>,
}
fn operator_eligible(roster: Option<&OperatorRoster>, name: &str, min_elite: Option<u64>) -> bool {
    let Some(roster) = roster else {
        return true;
    };
    let Some(training) = roster.0.get(name) else {
        return false;
    };
    min_elite.is_none_or(|required| training.elite.is_some_and(|elite| elite >= required))
}

#[allow(clippy::too_many_arguments)]
pub fn processing_phase(
    inventory_config: &InventoryConfig,
    strategy: &OrderedStringListMap,
    nine_colored_deer: Option<&NineColoredDeer>,
    catalog: &Value,
    catalog_commit: &str,
    inventory: &Inventory,
    roster: Option<&OperatorRoster>,
    index: usize,
) -> Result<PreparedProcessing> {
    let mut parsed_strategy = Vec::with_capacity(strategy.0.len());
    let mut seen_operators = BTreeSet::new();
    for (raw_op, tokens) in strategy.iter() {
        let Some((name, min_elite)) = parse_processing_operator(raw_op) else {
            return Err(invalid("invalid explicit processing operators"));
        };
        if name == NINE_COLORED_DEER {
            return Err(invalid(
                "九色鹿不能配置在 infrast.processing.strategy 中，请改用 infrast.processing.nine_colored_deer",
            ));
        }
        if !seen_operators.insert(name) {
            return Err(invalid("invalid explicit processing operators"));
        }
        parsed_strategy.push((name, min_elite, tokens));
    }
    if catalog_commit.len() != 40
        || !catalog_commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("processing catalog commit"));
    }
    let all = material_recipes(catalog, inventory_config)?;
    let mut selected = Vec::new();
    let mut attachments = BTreeMap::new();
    for (position, (operator, min_elite, tokens)) in parsed_strategy.into_iter().enumerate() {
        let allowed = allowed_items(&all, Some(tokens))?;
        if !operator_eligible(roster, operator, min_elite) {
            continue;
        }
        let filename = format!("processing-{index}-{position}.json");
        attachments.insert(filename.clone(),json!({"plans":[{"name":operator,"rooms":{"processing":[{"operators":[operator],"autofill":false,"sort":false}]}}]}));
        selected.push(ProcessingOperator {
            name: operator.to_string(),
            filename: format!("@file:{filename}"),
            allowed_items: allowed,
        });
    }
    let deer_plan = if let Some(deer) =
        nine_colored_deer.filter(|d| !d.padding_materials.is_empty())
    {
        let padding = padding_recipes(catalog, deer, inventory_config)?;
        if !padding.is_empty() && operator_eligible(roster, NINE_COLORED_DEER, None) {
            let crit_items = all
                .iter()
                .filter(|r| {
                    r.tier == Tier::T4
                        && !inventory_config
                            .material_target(&r.item_id, Some(&r.name), Some("T4"))
                            .is_zero()
                })
                .map(|r| r.item_id.clone())
                .collect();
            let filename = format!("processing-{index}-deer.json");
            attachments.insert(
                filename.clone(),
                json!({"plans":[{"name":NINE_COLORED_DEER,"rooms":{"processing":[{"operators":[NINE_COLORED_DEER],"autofill":false,"sort":false}]}}]}),
            );
            Some(NineColoredDeerPlan {
                filename: format!("@file:{filename}"),
                padding_recipes: padding,
                crit_items,
            })
        } else {
            None
        }
    } else {
        None
    };
    let recipes = all
        .into_iter()
        .filter(|r| {
            (r.target > 0
                && selected
                    .iter()
                    .any(|o| o.allowed_items.contains(&r.item_id)))
                || deer_plan
                    .as_ref()
                    .is_some_and(|d| d.crit_items.contains(&r.item_id))
        })
        .collect();
    let phase = ProcessingPhase {
        catalog_commit: catalog_commit.into(),
        recipes,
        stock: inventory.explicit_counts().clone(),
        before_task: index,
        navigation: format!("Planner@Processing{index}"),
        operators: selected,
        nine_colored_deer: deer_plan,
    };
    let resource_tasks = processing_nodes(&phase)?;
    Ok(PreparedProcessing {
        phase,
        attachments,
        resource_tasks,
    })
}
pub fn material_template(item_id: &str) -> String {
    format!("custom-maa-planner/custom-maa-planner-processing-material-{item_id}.png")
}

pub fn processing_nodes(phase: &ProcessingPhase) -> Result<BTreeMap<String, Value>> {
    let prefix = &phase.navigation;
    let mut nodes = graph_assets::nodes("processing", prefix, json!({}));
    for (index, recipe) in phase.recipes.iter().enumerate() {
        let names = ["Material", "MaterialName", "Recipe", "FindRecipe"];
        let aliases = names.map(|name| format!("{name}{index}"));
        let aliases = std::array::from_fn::<_, 4, _>(|i| (names[i], aliases[i].as_str()));
        nodes.extend(graph_assets::named_nodes(
            "processing-recipe",
            prefix,
            json!({"name":recipe.name,"template":material_template(&recipe.item_id)}),
            &aliases,
        ));
    }
    if let Some(deer) = &phase.nine_colored_deer {
        for (index, recipe) in deer.padding_recipes.iter().enumerate() {
            let names = ["Material", "MaterialName", "Recipe", "FindRecipe"];
            let aliases = names.map(|name| format!("Pad{name}{index}"));
            let aliases = std::array::from_fn::<_, 4, _>(|i| (names[i], aliases[i].as_str()));
            nodes.extend(graph_assets::named_nodes(
                "processing-recipe",
                prefix,
                json!({"name":recipe.name,"template":material_template(&recipe.item_id)}),
                &aliases,
            ));
        }
    }
    Ok(private_graph::prefix(nodes, prefix))
}
