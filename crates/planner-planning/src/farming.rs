use crate::{
    Error, Inventory, Result,
    activity::{ActivityData, ActivityStatus, SideStory, is_ss_reopen, local_time},
    catalog::{GameCatalog, StageKey, matches_story},
    invalid,
    shop::{ActivityMedicine, ShopPlan},
};
use chrono::{Datelike, Duration};
pub use planner_core::config::{CHIP_ITEM_IDS, FightPriority, StockTarget, valid_fallback_stage};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChipStage {
    pub stage: String,
    pub item_ids: [String; 2],
    pub weekdays: Vec<u32>,
    pub open_by_calendar: bool,
    pub reason: String,
}
fn all_open(activity: &ActivityData, now: i64) -> bool {
    activity
        .resource_collection
        .as_ref()
        .is_some_and(|r| r.is_resource_collection && r.window.status(now) == ActivityStatus::Active)
}
pub fn chip_calendar(activity: &ActivityData, now: i64) -> Result<Vec<ChipStage>> {
    let weekday = (local_time(now)? - Duration::hours(4))
        .weekday()
        .number_from_monday();
    let all = all_open(activity, now);
    let zones = [
        ("A", vec![1, 4, 5, 7], ["3261", "3231"], ["3262", "3232"]),
        ("B", vec![1, 2, 5, 6], ["3251", "3241"], ["3252", "3242"]),
        ("C", vec![3, 4, 6, 7], ["3211", "3271"], ["3212", "3272"]),
        ("D", vec![2, 3, 6, 7], ["3221", "3281"], ["3222", "3282"]),
    ];
    let mut result = Vec::new();
    for (zone, days, first, second) in zones {
        for (level, items) in [(1, first), (2, second)] {
            result.push(ChipStage {
                stage: format!("PR-{zone}-{level}"),
                item_ids: items.map(str::to_owned),
                weekdays: days.clone(),
                open_by_calendar: all || days.contains(&weekday),
                reason: if all {
                    "resource_collection"
                } else {
                    "weekly_calendar"
                }
                .into(),
            });
        }
    }
    Ok(result)
}
pub fn stage_open_by_calendar(activity: &ActivityData, stage: &str, now: i64) -> Result<bool> {
    if !valid_fallback_stage(stage) {
        return Err(invalid(format!("unsupported fallback stage {stage}")));
    }
    if stage.starts_with("PR-") {
        return Ok(chip_calendar(activity, now)?
            .iter()
            .any(|s| s.stage == stage && s.open_by_calendar));
    }
    let zone = stage.split('-').next().unwrap();
    let days: &[u32] = match zone {
        "AP" => &[1, 4, 6, 7],
        "CA" => &[2, 3, 5, 7],
        "CE" => &[2, 4, 6, 7],
        "LS" => &[1, 2, 3, 4, 5, 6, 7],
        "SK" => &[1, 3, 5, 6],
        _ => return Ok(true),
    };
    Ok(all_open(activity, now)
        || days.contains(
            &(local_time(now)? - Duration::hours(4))
                .weekday()
                .number_from_monday(),
        ))
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FarmingDecision {
    pub task_name: String,
    pub stage: String,
    pub reason: String,
    pub activity_key: Option<String>,
    pub drop: Option<String>,
    pub item_id: Option<String>,
    pub stock: Option<u64>,
    pub target: Option<u64>,
    pub deficit: Option<u64>,
}
impl FarmingDecision {
    fn new(name: &str, stage: &str, reason: &str) -> Self {
        Self {
            task_name: name.into(),
            stage: stage.into(),
            reason: reason.into(),
            activity_key: None,
            drop: None,
            item_id: None,
            stock: None,
            target: None,
            deficit: None,
        }
    }

    pub fn drop_goal(&self, shops: &[ShopPlan], now: i64) -> Option<(&str, u64)> {
        if self.activity_key.as_ref().is_some_and(|key| {
            is_ss_reopen(key)
                || !shops
                    .iter()
                    .any(|shop| shop.key == *key && shop.completed_for_farming(now))
        }) {
            return None;
        }
        let deficit = self.deficit?.min(i32::MAX as u64);
        (deficit != 0).then_some((self.item_id.as_deref()?, deficit))
    }

    pub fn medicine_policy<'a>(
        &self,
        activity: &ActivityData,
        shops: &'a [ShopPlan],
        stage: Option<&str>,
        now: i64,
    ) -> Option<(&'a str, ActivityMedicine)> {
        shops.iter().find_map(|shop| {
            let selected = self.activity_key.as_deref() == Some(&shop.key)
                && activity.active_side_stories(now).any(|story| {
                    story.key == shop.key
                        && story.name == shop.name
                        && story.stages.iter().any(|s| Some(s.value.as_str()) == stage)
                });
            selected
                .then(|| shop.medicine_policy(now))
                .flatten()
                .map(|policy| (shop.activity_id.as_str(), policy))
        })
    }
}
/// Decimal recommendations are compared exactly, without floating-point rounding.
fn efficiency(s: &str) -> Option<(String, String)> {
    let s = s.strip_prefix("搓玉效率")?.trim_start();
    let mut parts = s.split('.');
    let whole = parts.next()?;
    let fractional = parts.next().unwrap_or("");
    if parts.next().is_some()
        || whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fractional.bytes().all(|b| b.is_ascii_digit())
        || s.ends_with('.')
        || whole.bytes().chain(fractional.bytes()).all(|b| b == b'0')
    {
        return None;
    }
    Some((
        whole.trim_start_matches('0').to_owned(),
        fractional.trim_end_matches('0').to_owned(),
    ))
}
fn compare_decimal(a: &(String, String), b: &(String, String)) -> Ordering {
    a.0.len()
        .cmp(&b.0.len())
        .then_with(|| a.0.cmp(&b.0))
        .then_with(|| a.1.cmp(&b.1))
}
/// Equivalent Tier-3 skill summary stock, clamping each tier's surplus at 0 so a
/// sub-target lower tier never drags down the equivalent count.
pub fn equivalent_skill_summary_t3(s1: u64, s2: u64, s3: u64, keep: [u64; 3]) -> u64 {
    let excess1 = s1.saturating_sub(keep[0]);
    let excess2 = s2.saturating_sub(keep[1]);
    let from_1_as_2 = excess1 / 3;
    let from_12_as_3 = (from_1_as_2.saturating_add(excess2)) / 3;
    s3.saturating_add(from_12_as_3)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FarmingPolicy {
    pub task_name: String,
    pub garbage_activities: Vec<String>,
    pub priority: Vec<FightPriority>,
    pub chip_targets: Vec<(String, u64)>,
    pub purchase_certificate_target: u64,
    pub lmd_target: u64,
    pub skill_summary_targets: [u64; 3],
    pub material_targets: BTreeMap<String, StockTarget>,
    pub material_stages: Vec<(String, String)>,
    pub fallback_stages: Vec<String>,
}
impl FarmingPolicy {
    pub fn material_target(&self, item_id: &str) -> StockTarget {
        if let Some(&target) = self.material_targets.get(item_id) {
            return target;
        }
        let tier = crate::catalog::material_tier_key(item_id, None).unwrap_or("T3");
        self.material_targets
            .get(tier)
            .copied()
            .unwrap_or(StockTarget::Count(0))
    }

    pub(crate) fn decide_stock(
        &self,
        activity: &ActivityData,
        inventory: &Inventory,
        now: i64,
    ) -> Result<FarmingDecision> {
        decide_stock_farming(activity, inventory, now, self)
    }
}

/// Frozen planning inputs. Drop credits only affect subsequent choices in this Fight.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct FarmingAccess {
    pub activity_id: String,
    pub activity_name: String,
    pub stages: BTreeMap<String, StageKey>,
}

impl FarmingAccess {
    pub(crate) fn for_story(
        catalog: &GameCatalog,
        activity: &ActivityData,
        policy: &FarmingPolicy,
        now: i64,
    ) -> Option<Self> {
        let story = activity
            .active_side_stories(now)
            .filter(|story| !policy.garbage_activities.contains(&story.key))
            .min_by_key(|story| story.window.ends_at)?;
        let mut candidates = catalog.activity_table["basicInfo"]
            .as_object()?
            .iter()
            .filter(|(_, row)| {
                matches_story(row, story)
                    && row["startTime"].as_i64().is_some_and(|start| start <= now)
                    && row["endTime"].as_i64().is_some_and(|end| now <= end)
            });
        let (id, _) = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }
        let stages = catalog
            .stages()
            .iter()
            .filter_map(|(stage_id, stage)| {
                let zone = stage["zoneId"].as_str()?;
                let code = stage["code"].as_str()?;
                (catalog.activity_table["zoneToActivity"][zone] == id.as_str()
                    && stage["difficulty"] == "NORMAL"
                    && story
                        .stages
                        .iter()
                        .any(|recommendation| recommendation.value == code))
                .then(|| (code.into(), (stage_id.clone(), false)))
            })
            .collect();
        Some(Self {
            activity_id: id.clone(),
            activity_name: story.name.clone(),
            stages,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FarmingContinuation {
    pub(crate) activity: ActivityData,
    pub(crate) inventory: Inventory,
    pub(crate) policy: FarmingPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) access: Option<FarmingAccess>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) known_completed: BTreeSet<StageKey>,
    pub baseline_medicine: Option<serde_json::Value>,
}
impl FarmingContinuation {
    pub fn activity_id(&self) -> Option<&str> {
        self.access.as_ref().map(|scope| scope.activity_id.as_str())
    }

    pub fn select(
        &self,
        now: i64,
        completed: Option<&BTreeSet<StageKey>>,
    ) -> Result<FarmingDecision> {
        let permitted = self.access.as_ref().map(|scope| {
            let stages = scope
                .stages
                .iter()
                .filter_map(|(code, stage)| {
                    (self.known_completed.contains(stage)
                        || completed.is_some_and(|cleared| cleared.contains(stage)))
                    .then_some(code.as_str())
                })
                .collect::<BTreeSet<_>>();
            (scope.activity_name.as_str(), stages)
        });
        decide_farming_with_access(
            &self.activity,
            &self.inventory,
            now,
            &self.policy,
            permitted.as_ref(),
        )
    }

    pub fn medicine_policy<'a>(
        &self,
        decision: &FarmingDecision,
        shops: &'a [ShopPlan],
        stage: Option<&str>,
        now: i64,
    ) -> Option<(&'a str, ActivityMedicine)> {
        decision.medicine_policy(&self.activity, shops, stage, now)
    }

    pub fn garbage_activities(self) -> Vec<String> {
        self.policy.garbage_activities
    }

    pub fn after_drops(
        &mut self,
        drops: BTreeMap<String, u64>,
        shops: &[ShopPlan],
        now: i64,
        completed: Option<&BTreeSet<StageKey>>,
    ) -> Result<Option<FarmingDecision>> {
        self.inventory.credit_drops(drops);
        self.policy.garbage_activities = shops
            .iter()
            .filter(|shop| shop.garbage_with_inventory(now, &self.inventory))
            .map(|shop| shop.key.clone())
            .collect();
        let decision = self.select(now, completed);
        match decision {
            Ok(decision) => {
                // Commerce for an unfinished activity is owned by the prepared phases.
                let can_farm =
                    decision.activity_key.is_none() || decision.drop_goal(shops, now).is_some();
                Ok(can_farm.then_some(decision))
            }
            Err(Error::FallbackUnavailable) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

pub fn decide_farming(
    activity: &ActivityData,
    depot: &Inventory,
    now: i64,
    policy: &FarmingPolicy,
) -> Result<FarmingDecision> {
    decide_farming_with_access(activity, depot, now, policy, None)
}

fn decide_farming_with_access(
    activity: &ActivityData,
    depot: &Inventory,
    now: i64,
    policy: &FarmingPolicy,
    cleared: Option<&(&str, BTreeSet<&str>)>,
) -> Result<FarmingDecision> {
    let mut active: Vec<_> = activity
        .active_side_stories(now)
        .filter(|s| !policy.garbage_activities.contains(&s.key))
        .filter(|s| cleared.is_none_or(|(name, _)| s.name == *name))
        .collect();
    active.sort_by_key(|s| s.window.ends_at);
    let fallback = &policy.fallback_stages;
    let Some(story) = active.first() else {
        return policy.decide_stock(activity, depot, now);
    };
    let event_fallback = || {
        if cleared.is_some() {
            return policy.decide_stock(activity, depot, now);
        }
        select_fallback(
            activity,
            now,
            &policy.task_name,
            fallback
                .iter()
                .filter(|s| !s.starts_with("PR-") && *s != "AP-5"),
        )
    };
    let materials: Vec<_> = story
        .stages
        .iter()
        .filter(|s| !s.drop.is_empty() && s.drop.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    if cleared.is_none() && (materials.is_empty() || materials.iter().any(|s| s.value.is_empty())) {
        return Err(invalid(format!(
            "{}: missing material recommendation",
            story.key
        )));
    }
    let retired_stages: BTreeSet<_> = materials
        .iter()
        .filter(|s| policy.material_target(&s.drop).is_zero())
        .map(|s| s.value.as_str())
        .collect();
    let accessible = |code: &str| cleared.is_none_or(|(_, stages)| stages.contains(code));
    let allowed = |code: &str| accessible(code) && !retired_stages.contains(code);

    // 1. Allowed SideStory materials below their finite inventory target (lowest stock first).
    let below_target = materials
        .iter()
        .copied()
        .filter(|s| allowed(&s.value))
        .filter_map(|s| {
            let target = policy.material_target(&s.drop).as_finite()?;
            let stock = depot.count(&s.drop);
            (stock < target).then_some((s, stock, target))
        })
        .min_by_key(|(_, stock, _)| *stock);
    if let Some((selected, stock, target)) = below_target {
        let mut d = FarmingDecision::new(
            &policy.task_name,
            &selected.value,
            "排除不需要材料后，选择尚未达到库存保持目标且库存最低的活动材料",
        );
        d.activity_key = Some(story.key.clone());
        d.drop = Some(selected.drop.clone());
        d.item_id = Some(selected.drop.clone());
        d.stock = Some(stock);
        d.target = Some(target);
        d.deficit = Some(target - stock);
        return Ok(d);
    }

    // 2. Orundum efficiency recommendation on non-retired accessible stages.
    let mut best = None;
    for stage in &story.stages {
        if !stage.drop.starts_with("搓玉效率") {
            continue;
        }
        if !accessible(&stage.value) || retired_stages.contains(stage.value.as_str()) {
            continue;
        }
        let value = efficiency(&stage.drop)
            .ok_or_else(|| invalid(format!("{}: invalid efficiency recommendation", story.key)))?;
        if stage.value.is_empty() {
            return Err(invalid("empty efficiency stage"));
        }
        if best
            .as_ref()
            .is_none_or(|(_, v)| compare_decimal(&value, v) == Ordering::Greater)
        {
            best = Some((stage, value));
        }
    }
    if let Some((selected, _)) = best {
        return Ok(event_stage(
            story,
            &policy.task_name,
            &selected.value,
            &selected.drop,
            "没有需要补库存的材料，选择活动搓玉效率推荐关卡",
        ));
    }

    // 3. Lowest-stock accessible allowed material.
    if let Some((stage, _)) = materials
        .iter()
        .copied()
        .filter(|s| allowed(&s.value))
        .map(|s| (s, depot.count(&s.drop)))
        .min_by_key(|(_, stock)| *stock)
    {
        return Ok(event_stage(
            story,
            &policy.task_name,
            &stage.value,
            &stage.drop,
            "没有适用的搓玉效率推荐，选择当前库存最低的可刷活动材料",
        ));
    }

    // 4. Extreme fallback: globally retired material with lowest stock.
    if let Some((stage, _)) = materials
        .iter()
        .copied()
        .filter(|s| accessible(&s.value))
        .map(|s| (s, depot.count(&s.drop)))
        .min_by_key(|(_, stock)| *stock)
    {
        return Ok(event_stage(
            story,
            &policy.task_name,
            &stage.value,
            &stage.drop,
            "活动所有材料均不需要且无可用搓玉推荐，回退至当前库存最低的活动材料",
        ));
    }
    event_fallback()
}

fn event_stage(
    story: &SideStory,
    task: &str,
    stage: &str,
    drop: &str,
    reason: &str,
) -> FarmingDecision {
    let mut d = FarmingDecision::new(task, stage, reason);
    d.activity_key = Some(story.key.clone());
    d.drop = Some(drop.into());
    d
}
pub fn decide_stock_farming(
    activity: &ActivityData,
    depot: &Inventory,
    now: i64,
    policy: &FarmingPolicy,
) -> Result<FarmingDecision> {
    let name = &policy.task_name;
    let stages = chip_calendar(activity, now)?;
    for &category in &policy.priority {
        match category {
            FightPriority::Chips => {
                let mut best: Option<(&str, u64, u64, &str)> = None;
                for (item, target) in &policy.chip_targets {
                    if !CHIP_ITEM_IDS.contains(&item.as_str()) {
                        return Err(invalid("unsupported chip ID"));
                    }
                    if let Some(stage) = stages
                        .iter()
                        .find(|s| s.open_by_calendar && s.item_ids.contains(item))
                    {
                        let stock = depot.count(item);
                        if *target > stock
                            && best.is_none_or(|(_, _, old_stock, _)| stock < old_stock)
                        {
                            best = Some((item, *target, stock, &stage.stage));
                        }
                    }
                }
                if let Some((item, target, stock, stage)) = best {
                    let deficit = target - stock;
                    let mut d = FarmingDecision::new(
                        name,
                        stage,
                        "今日开放的芯片本中，选择未达目标且当前库存最低的芯片",
                    );
                    d.item_id = Some(item.into());
                    d.stock = Some(stock);
                    d.target = Some(target);
                    d.deficit = Some(deficit);
                    return Ok(d);
                }
            }
            FightPriority::PurchaseCertificates => {
                let stock = depot.count("4006");
                let target = policy.purchase_certificate_target;
                if stock < target && stage_open_by_calendar(activity, "AP-5", now)? {
                    let mut decision = FarmingDecision::new(name, "AP-5", "按优先级补充采购凭证");
                    decision.item_id = Some("4006".into());
                    decision.stock = Some(stock);
                    decision.target = Some(target);
                    decision.deficit = Some(target - stock);
                    return Ok(decision);
                }
            }
            FightPriority::Materials => {
                let mut best: Option<(&str, u64, u64, &str)> = None;
                for (item, stage) in &policy.material_stages {
                    let Some(target) = policy.material_target(item).as_finite() else {
                        continue;
                    };
                    if target == 0 {
                        continue;
                    }
                    let stock = depot.count(item);
                    if stock < target
                        && stage_open_by_calendar(activity, stage, now)?
                        && best.is_none_or(|(_, _, old_stock, _)| stock < old_stock)
                    {
                        best = Some((item, target, stock, stage));
                    }
                }
                if let Some((item, target, stock, stage)) = best {
                    let mut decision = FarmingDecision::new(
                        name,
                        stage,
                        "按优先级补充未达库存目标且当前库存最低的主线材料",
                    );
                    decision.item_id = Some(item.into());
                    decision.stock = Some(stock);
                    decision.target = Some(target);
                    decision.deficit = Some(target - stock);
                    return Ok(decision);
                }
            }
            FightPriority::Lmd => {
                let stock = depot.count("4001");
                let target = policy.lmd_target;
                if stock < target && stage_open_by_calendar(activity, "CE-6", now)? {
                    let mut decision = FarmingDecision::new(name, "CE-6", "按优先级补充龙门币");
                    decision.item_id = Some("4001".into());
                    decision.stock = Some(stock);
                    decision.target = Some(target);
                    decision.deficit = Some(target - stock);
                    return Ok(decision);
                }
            }
            FightPriority::SkillSummaries => {
                let equiv = equivalent_skill_summary_t3(
                    depot.count("3301"),
                    depot.count("3302"),
                    depot.count("3303"),
                    policy.skill_summary_targets,
                );
                let target = policy.skill_summary_targets[2];
                if equiv < target && stage_open_by_calendar(activity, "CA-5", now)? {
                    let mut decision = FarmingDecision::new(
                        name,
                        "CA-5",
                        "等效 3 级技巧概要低于库存保持目标，补充技巧概要",
                    );
                    decision.item_id = Some("3303".into());
                    decision.stock = Some(equiv);
                    decision.target = Some(target);
                    decision.deficit = Some(target - equiv);
                    return Ok(decision);
                }
            }
        }
    }
    select_fallback(activity, now, name, policy.fallback_stages.iter())
}
fn select_fallback<'a>(
    activity: &ActivityData,
    now: i64,
    name: &str,
    fallback: impl Iterator<Item = &'a String>,
) -> Result<FarmingDecision> {
    for stage in fallback {
        if stage_open_by_calendar(activity, stage, now)? {
            return Ok(FarmingDecision::new(
                name,
                stage,
                "按后备关卡顺序选择开放关卡",
            ));
        }
    }
    Err(Error::FallbackUnavailable)
}
pub(crate) fn valid_efficiency(text: &str) -> bool {
    efficiency(text).is_some()
}
