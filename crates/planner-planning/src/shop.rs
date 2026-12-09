//! Full activity scope and explicit purchase evidence, separate from Core status.
use crate::{
    Inventory, Result,
    activity::{ActivityData, SideStory, is_ss_reopen},
    catalog::{GameCatalog, StageKey, activity_scope, ss_reopen_scope},
    daily::validate_png,
    graph_assets, invalid, object,
    private_graph::{self, Nodes},
    text,
};
pub use planner_core::config::valid_image_name;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
pub const NAVIGATION_REVISION: &str = "2026-11-12.4";
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NavigationAssets {
    pub entries: BTreeMap<String, Vec<NavigationEntry>>,
    pub shop_ready: Vec<String>,
    pub images: BTreeMap<String, Vec<u8>>,
    pub source: Value,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NavigationEntry {
    pub template: String,
    #[serde(rename = "rectMove")]
    pub rect_move: [i32; 4],
    pub size: [u32; 2],
}
impl NavigationAssets {
    pub fn validate_image_names(&self) -> Result<()> {
        let entries = self.entries.values().flatten().map(|entry| &entry.template);
        if self
            .images
            .keys()
            .chain(&self.shop_ready)
            .chain(entries)
            .any(|name| !valid_image_name(name))
        {
            return Err(invalid("invalid private navigation template name"));
        }
        Ok(())
    }
    pub fn validate(&self) -> Result<()> {
        self.validate_image_names()?;
        for bytes in self.images.values() {
            validate_png(bytes)?;
        }
        for role in ["shop", "missions"] {
            for entry in self.entries.get(role).into_iter().flatten() {
                let [x, y, w, h] = entry.rect_move;
                if !self.images.contains_key(&entry.template)
                    || entry.size.contains(&0)
                    || x < 0
                    || y < 0
                    || w != 1
                    || h != 1
                    || x as u32 >= entry.size[0]
                    || y as u32 >= entry.size[1]
                {
                    return Err(invalid("navigation entry template/size/relative click"));
                }
            }
        }
        if self
            .shop_ready
            .iter()
            .any(|name| !self.images.contains_key(name))
            || self.entries.get("shop").is_some_and(|v| !v.is_empty()) && self.shop_ready.is_empty()
        {
            return Err(invalid("shop readiness templates missing"));
        }
        Ok(())
    }
}
pub fn canonical(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<_, _> = m.iter().map(|(k, v)| (k.clone(), canonical(v))).collect();
            Value::Object(sorted.into_iter().collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
        _ => v.clone(),
    }
}
pub fn fingerprint(value: &Value) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(&canonical(value)).expect("JSON Value"),
    ))
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationStatus {
    #[default]
    Untried,
    Succeeded,
    Disabled,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShopEligibility {
    ActivityClosed,
    CatalogIncomplete,
    RegionsNotOpen,
    RegionClosed,
    StagesIncomplete,
    Ready,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MissionPageSource {
    pub table: String,
    pub catalog_commit: String,
    pub activity_id: String,
    pub mission_ids: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MaterialGoal {
    pub item_id: String,
    pub target: u64,
    pub stock: Option<u64>,
    pub exempt: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShopPlan {
    pub activity_id: String,
    pub key: String,
    pub name: String,
    pub fingerprint: String,
    pub catalog_commit: String,
    pub catalog_complete: bool,
    pub zones: Vec<String>,
    pub required: Vec<StageKey>,
    pub completed: BTreeSet<StageKey>,
    pub missing: Vec<StageKey>,
    pub blacklist: Vec<String>,
    pub available_from: i64,
    pub available_until: i64,
    pub all_regions_from: i64,
    pub all_regions_until: i64,
    /// Full combat scope, including regions the rerun shop does not require.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub all_stages_window: Option<std::ops::Range<i64>>,
    pub activity_labels: Vec<String>,
    pub mission_texts: Vec<String>,
    pub mission_page_source: MissionPageSource,
    pub navigation_assets: NavigationAssets,
    pub navigation_revision: String,
    pub navigation_status: NavigationStatus,
    pub claim_roi: Option<[u32; 4]>,
    pub eligibility: ShopEligibility,
    pub materials: Vec<MaterialGoal>,
    pub materials_complete: bool,
    pub shop_completed: bool,
    pub garbage: bool,
}
impl ShopPlan {
    pub(crate) fn completed_for_farming(&self, now: i64) -> bool {
        self.shop_completed
            && shop_eligibility(self, &self.completed, now) == ShopEligibility::Ready
    }

    pub(crate) fn garbage_with_inventory(&self, now: i64, inventory: &Inventory) -> bool {
        self.is_garbage(
            now,
            self.materials_met(|goal| Some(inventory.count(&goal.item_id))),
        )
    }

    fn materials_met(&self, stock: impl Fn(&MaterialGoal) -> Option<u64>) -> bool {
        !self.materials.is_empty()
            && self
                .materials
                .iter()
                .all(|goal| stock(goal).is_some_and(|stock| stock >= goal.target))
    }

    fn is_garbage(&self, now: i64, materials_complete: bool) -> bool {
        self.completed_for_farming(now) && (is_ss_reopen(&self.key) || materials_complete)
    }

    pub fn recovery_deadline(&self, now: i64) -> Option<i64> {
        let window = self.all_stages_window.as_ref()?;
        if self.garbage || !window.contains(&now) {
            return None;
        }
        // The all-open interval can end when the first region closes. Use
        // the announced combat deadline when it extends beyond that interval.
        let cutoff = self.available_until.saturating_add(1);
        let announced = if cutoff.rem_euclid(86_400) == 20 * 3600 {
            cutoff
        } else {
            self.available_until
        };
        Some(window.end.max(announced))
    }
    pub(crate) fn medicine_policy(&self, now: i64) -> Option<ActivityMedicine> {
        self.recovery_deadline(now)?;
        if self.materials_complete && !self.shop_completed {
            Some(ActivityMedicine::OneAtATime)
        } else if self
            .materials
            .iter()
            .any(|goal| goal.stock.is_some_and(|stock| stock < goal.target))
        {
            Some(ActivityMedicine::Unlimited)
        } else {
            None
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ActivityMedicine {
    OneAtATime,
    Unlimited,
}
pub fn shop_eligibility(
    plan: &ShopPlan,
    completed: &BTreeSet<StageKey>,
    now: i64,
) -> ShopEligibility {
    if !(plan.available_from..plan.available_until).contains(&now) {
        ShopEligibility::ActivityClosed
    } else if !plan.catalog_complete || plan.required.is_empty() {
        ShopEligibility::CatalogIncomplete
    } else if now < plan.all_regions_from {
        ShopEligibility::RegionsNotOpen
    } else if now >= plan.all_regions_until {
        ShopEligibility::RegionClosed
    } else if !plan.required.iter().all(|s| completed.contains(s)) {
        ShopEligibility::StagesIncomplete
    } else {
        ShopEligibility::Ready
    }
}
pub fn garbage_materials(
    story: &SideStory,
    inventory_config: &planner_core::config::InventoryConfig,
    inventory: Option<&Inventory>,
) -> Vec<MaterialGoal> {
    let mut seen = BTreeSet::new();
    let mut materials = vec![];
    for stage in &story.stages {
        let drop = &stage.drop;
        if drop.is_empty()
            || !drop.bytes().all(|b| b.is_ascii_digit())
            || !seen.insert(drop.clone())
        {
            continue;
        }
        let tier = crate::catalog::material_tier_key(drop, None).or(Some("T3"));
        let configured = inventory_config.material_target(drop, None, tier);
        let exempt = configured.is_zero() || configured.is_infinite();
        materials.push(MaterialGoal {
            item_id: drop.clone(),
            target: if exempt {
                0
            } else {
                configured.as_finite().unwrap_or(0)
            },
            stock: inventory.map(|i| i.count(drop)),
            exempt,
        });
    }
    materials
}
fn strip_tags(text: &str) -> String {
    let mut output = String::new();
    let mut tag = false;
    for c in text.chars() {
        if c == '<' {
            tag = true;
        } else if c == '>' && tag {
            tag = false;
        } else if !tag {
            output.push(c);
        }
    }
    output.trim().into()
}
pub fn mission_page_data(
    catalog: &GameCatalog,
    id: &str,
) -> Result<(Vec<String>, Vec<String>, MissionPageSource)> {
    let mut texts = vec![];
    let mut ids = vec![];
    if let Some(data) = catalog
        .activity_table
        .get("missionData")
        .and_then(Value::as_array)
    {
        for row in data {
            if row["missionGroup"].as_str() != Some(id) {
                continue;
            }
            let Some(identifier) = row["id"].as_str().filter(|v| !v.is_empty()) else {
                continue;
            };
            let Some(description) = row["description"].as_str().filter(|s| !s.trim().is_empty())
            else {
                continue;
            };
            let description = strip_tags(description);
            if description.is_empty() {
                continue;
            }
            ids.push(identifier.into());
            if !texts.contains(&description) {
                texts.push(description);
            }
        }
    }
    Ok((
        catalog.labels(id)?,
        texts,
        MissionPageSource {
            table: "activity_table.missionData".into(),
            catalog_commit: catalog.commit.clone(),
            activity_id: id.into(),
            mission_ids: ids,
        },
    ))
}
pub fn prepare_shops(
    catalog: &GameCatalog,
    activity: &ActivityData,
    now: i64,
    navigation: &BTreeMap<String, NavigationAssets>,
    blacklist: &[String],
) -> Result<Vec<ShopPlan>> {
    let mut output = vec![];
    for story in activity.active_side_stories(now) {
        let candidates: Vec<_> = object(&catalog.activity_table["basicInfo"])?
            .values()
            .filter(|v| {
                crate::catalog::matches_story(v, story)
                    && v["startTime"].as_i64().is_some_and(|s| s <= now)
                    && v["endTime"].as_i64().is_some_and(|e| now <= e)
            })
            .collect();
        if candidates.len() != 1 {
            return Err(invalid(format!(
                "activity {} has no unique shop owner",
                story.key
            )));
        }
        let id = text(candidates[0], "id")?;
        let assets = navigation.get(&id).cloned().unwrap_or_default();
        assets.validate()?;
        let reopen = is_ss_reopen(&story.key);
        let scope = if reopen {
            ss_reopen_scope(catalog, &id, None)?
        } else {
            activity_scope(catalog, &id, None)?
        };
        let combat_window = if reopen {
            activity_scope(catalog, &id, None)
                .ok()
                .and_then(|scope| scope.all_stages_window(catalog))
        } else {
            scope.all_stages_window(catalog)
        };
        let all_stages_window = combat_window.and_then(|window| {
            let start = window.start.max(story.window.starts_at);
            let end = window
                .end
                .min(candidates[0]["endTime"].as_i64()?.checked_add(1)?);
            (start < end).then_some(start..end)
        });
        let navigation_revision = format!("{NAVIGATION_REVISION}:{}", fingerprint(&assets.source));
        let mut identity = json!({"activity_id":id,"zones":scope.zones,"required":scope.required,"blacklist":blacklist});
        if reopen {
            identity["policy"] = json!("ss_reopen");
        }
        let fingerprint = fingerprint(&identity);
        let (labels, texts, source) = mission_page_data(catalog, &id)?;
        output.push(ShopPlan {
            activity_id: id,
            key: story.key.clone(),
            name: story.name.clone(),
            fingerprint,
            catalog_commit: catalog.commit.clone(),
            catalog_complete: scope.catalog_complete,
            zones: scope.zones,
            required: scope.required,
            completed: BTreeSet::new(),
            missing: vec![],
            blacklist: blacklist.to_vec(),
            available_from: story.window.starts_at,
            available_until: story.window.ends_at,
            all_regions_from: scope.all_regions_from.unwrap_or(story.window.ends_at),
            all_regions_until: scope.all_regions_until.unwrap_or(story.window.starts_at),
            all_stages_window,
            activity_labels: labels,
            mission_texts: texts,
            mission_page_source: source,
            navigation_assets: assets,
            navigation_revision,
            navigation_status: NavigationStatus::Untried,
            claim_roi: None,
            eligibility: ShopEligibility::StagesIncomplete,
            materials: vec![],
            materials_complete: false,
            shop_completed: false,
            garbage: false,
        });
    }
    Ok(output)
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShopProof {
    pub activity_id: String,
    pub fingerprint: String,
    pub started: bool,
    pub chain_completed: bool,
    pub completion_reference: Option<String>,
    pub insufficient_currency_reference: Option<String>,
    pub observed_at: i64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShopOutcome {
    Completed,
    InsufficientCurrency,
    Unknown,
}
impl ShopProof {
    pub fn outcome(&self) -> ShopOutcome {
        if !self.started || !self.chain_completed {
            return ShopOutcome::Unknown;
        }
        if self
            .insufficient_currency_reference
            .as_ref()
            .is_some_and(|s| !s.is_empty())
        {
            ShopOutcome::InsufficientCurrency
        } else if self.started
            && self.chain_completed
            && self
                .completion_reference
                .as_ref()
                .is_some_and(|s| !s.is_empty())
        {
            ShopOutcome::Completed
        } else {
            ShopOutcome::Unknown
        }
    }
}
pub struct ShopInputs<'a> {
    pub navigation: &'a BTreeMap<String, NavigationAssets>,
    pub completed: &'a BTreeMap<String, BTreeSet<StageKey>>,
    pub proofs: &'a BTreeMap<String, ShopProof>,
    pub navigation_status: &'a BTreeMap<String, NavigationStatus>,
    pub claim_rois: &'a BTreeMap<String, [u32; 4]>,
    pub inventory: Option<&'a Inventory>,
}
impl Default for ShopInputs<'_> {
    fn default() -> Self {
        static N: std::sync::LazyLock<BTreeMap<String, NavigationAssets>> =
            std::sync::LazyLock::new(BTreeMap::new);
        static C: std::sync::LazyLock<BTreeMap<String, BTreeSet<StageKey>>> =
            std::sync::LazyLock::new(BTreeMap::new);
        static P: std::sync::LazyLock<BTreeMap<String, ShopProof>> =
            std::sync::LazyLock::new(BTreeMap::new);
        static S: std::sync::LazyLock<BTreeMap<String, NavigationStatus>> =
            std::sync::LazyLock::new(BTreeMap::new);
        static R: std::sync::LazyLock<BTreeMap<String, [u32; 4]>> =
            std::sync::LazyLock::new(BTreeMap::new);
        Self {
            navigation: &N,
            completed: &C,
            proofs: &P,
            navigation_status: &S,
            claim_rois: &R,
            inventory: None,
        }
    }
}
pub fn prepare_shop_context(
    catalog: &GameCatalog,
    activity: &ActivityData,
    now: i64,
    schedule: &planner_core::config::Schedule,
    input: ShopInputs<'_>,
) -> Result<Vec<ShopPlan>> {
    let mut plans = prepare_shops(
        catalog,
        activity,
        now,
        input.navigation,
        &schedule.sidestory.shop_blacklist,
    )?;
    for plan in &mut plans {
        plan.completed = input
            .completed
            .get(&plan.activity_id)
            .cloned()
            .unwrap_or_default();
        plan.missing = plan
            .required
            .iter()
            .filter(|k| !plan.completed.contains(*k))
            .cloned()
            .collect();
        plan.eligibility = shop_eligibility(plan, &plan.completed, now);
        plan.navigation_status = input
            .navigation_status
            .get(&plan.activity_id)
            .copied()
            .unwrap_or_default();
        let story = activity
            .side_stories
            .iter()
            .find(|s| s.key == plan.key)
            .ok_or_else(|| invalid("shop story identity missing"))?;
        plan.materials = garbage_materials(story, &schedule.inventory, input.inventory);
        plan.materials_complete = plan.materials_met(|goal| goal.stock);
        plan.shop_completed = input.proofs.get(&plan.activity_id).is_some_and(|proof| {
            proof.activity_id == plan.activity_id
                && proof.fingerprint == plan.fingerprint
                && (plan.available_from..plan.available_until).contains(&proof.observed_at)
                && proof.observed_at <= now
                && proof.outcome() == ShopOutcome::Completed
        });
        plan.garbage = plan.is_garbage(now, plan.materials_complete);
        if let Some(roi) = input.claim_rois.get(&crate::rewards::reward_roi_key(plan)) {
            if !crate::rewards::valid_roi(*roi) {
                return Err(invalid("invalid cached claim ROI"));
            }
            plan.claim_roi = Some(*roi);
        }
    }
    Ok(plans)
}
pub fn shop_navigation(plan: &ShopPlan, prefix: &str, missions: bool) -> Result<Nodes> {
    plan.navigation_assets.validate()?;
    let role = if missions { "missions" } else { "shop" };
    let entries = plan
        .navigation_assets
        .entries
        .get(role)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid("activity navigation entry templates missing"))?;
    if plan.navigation_assets.shop_ready.is_empty() {
        return Err(invalid("activity shop readiness templates missing"));
    }
    let n = |s: &str| format!("{prefix}@{s}");
    let keys: Vec<_> = (0..entries.len())
        .map(|i| {
            if i == 0 {
                "Entry".into()
            } else {
                format!("Entry{i}")
            }
        })
        .collect();
    let entry_names: Vec<_> = keys.iter().map(|key| n(key)).collect();
    let mut direct = vec![n("ShopReady")];
    direct.extend(entry_names.iter().cloned());
    direct.push(n("DirectMiss"));
    let mut nodes = private_graph::home(prefix);
    nodes.extend(graph_assets::nodes("terminal", prefix, json!({})));
    nodes.extend(graph_assets::nodes(
        "shop",
        prefix,
        json!({"direct":direct,"shop_ready":plan.navigation_assets.shop_ready}),
    ));
    nodes.extend(private_graph::page(
        prefix,
        "ShopReady",
        &keys,
        "FromActivity",
    ));
    nodes.extend(private_graph::entry(
        prefix,
        "Open",
        &plan.name,
        &plan.activity_labels,
        entry_names,
    ));
    for (key, entry) in keys.iter().zip(entries) {
        nodes.extend(graph_assets::named_nodes(
            "shop-entry",
            prefix,
            json!({"template":entry.template,"rect_move":entry.rect_move}),
            &[("Entry", key)],
        ));
    }
    Ok(private_graph::prefix(nodes, prefix))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShopPhase {
    pub plan: ShopPlan,
    pub after_task: usize,
    pub navigation: String,
    pub purchase_params: Value,
    pub blocked_reason: Option<String>,
    pub requires_live_eligibility: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_fight_reward: Option<crate::rewards::RewardTask>,
}
pub fn phase(
    plan: &ShopPlan,
    after_task: usize,
    index: usize,
) -> Result<Option<(ShopPhase, Nodes)>> {
    if plan.garbage {
        return Ok(None);
    }
    let prefix = format!("Planner@Shop{index}");
    let nodes = if plan
        .navigation_assets
        .entries
        .get("shop")
        .is_some_and(|v| !v.is_empty())
    {
        shop_navigation(plan, &prefix, false)?
    } else {
        Nodes::new()
    };
    Ok(Some((
        ShopPhase {
            plan: plan.clone(),
            after_task,
            navigation: prefix,
            blocked_reason: if nodes.is_empty() {
                Some("entry_missing".into())
            } else {
                None
            },
            requires_live_eligibility: true,
            after_fight_reward: None,
            purchase_params: json!({"task_names":["SS@Store@Begin"],"params":{"event_shop":{"blacklist":plan.blacklist}}}),
        },
        nodes,
    )))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShopEvent {
    Started,
    PurchaseCompleted { reference: String },
    Underfunded { reference: String },
    ChainCompleted,
    ChainError,
}
/// Reduce only this purchase attempt's events in order; a later error clears
/// chain completion. Underfunded evidence is sticky for the whole attempt.
pub fn reduce_shop_events(
    activity_id: &str,
    scope_fingerprint: &str,
    events: &[ShopEvent],
    observed_at: i64,
) -> ShopProof {
    let mut proof = ShopProof {
        activity_id: activity_id.into(),
        fingerprint: scope_fingerprint.into(),
        started: false,
        chain_completed: false,
        completion_reference: None,
        insufficient_currency_reference: None,
        observed_at,
    };
    for event in events {
        match event {
            ShopEvent::Started => proof.started = true,
            ShopEvent::PurchaseCompleted { reference } => {
                proof.completion_reference = Some(reference.clone());
            }
            ShopEvent::Underfunded { reference } => {
                proof.insufficient_currency_reference = Some(reference.clone());
            }
            ShopEvent::ChainCompleted => proof.chain_completed = true,
            ShopEvent::ChainError => proof.chain_completed = false,
        }
    }
    proof
}
