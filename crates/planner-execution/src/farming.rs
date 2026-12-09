//! Continue an expert Fight only on matching, cumulative native drop evidence.
use crate::{
    BusinessResult, BusinessStatus, Result,
    driver::{Driver, completed},
    evidence::{TaskGoal, TaskObservation, three_star_drops},
    invalid,
};
use planner_planning::{
    catalog::StageKey,
    daily::DailyPlan,
    farming::{FarmingContinuation, FarmingDecision},
    shop::ActivityMedicine,
};
use planner_runtime::core::Task;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn configure<'a>(
    task: &mut Task,
    decision: &FarmingDecision,
    farming: &FarmingContinuation,
    plan: &'a DailyPlan,
    now: i64,
) -> Result<(Option<&'a str>, bool)> {
    let params = task
        .params
        .as_object_mut()
        .ok_or_else(|| invalid("farming params must be an object"))?;
    params.insert("stage".into(), json!(decision.stage));
    let stage = plan
        .core
        .get("Fight", "stage")
        .map_or(Some(decision.stage.as_str()), Value::as_str);
    match farming.medicine_policy(decision, &plan.shop_contexts, stage, now) {
        Some((activity, ActivityMedicine::OneAtATime)) => {
            params.insert("medicine".into(), json!(0));
            return Ok((Some(activity), false));
        }
        Some((_, ActivityMedicine::Unlimited)) => {
            params.insert("medicine".into(), json!(i32::MAX));
        }
        None => {}
    }
    if plan.core.get("Fight", "stage").is_none()
        && plan.core.get("Fight", "drops").is_none()
        && !params.contains_key("drops")
        && let Some((item, deficit)) = decision.drop_goal(&plan.shop_contexts, now)
    {
        params.insert("drops".into(), json!({item: deficit}));
        let times = plan
            .core
            .get("Fight", "times")
            .or_else(|| params.get("times"));
        return Ok((
            None,
            times.is_none_or(|times| times.as_i64() == Some(i64::from(i32::MAX))),
        ));
    }
    Ok((None, false))
}

fn reached_goal(task: &Task, observation: &TaskObservation) -> Option<BTreeMap<String, u64>> {
    if !completed(observation) {
        return None;
    }
    let stage = task.params["stage"].as_str()?;
    let mut goals = task.params["drops"].as_object()?.iter();
    let (item, quantity) = goals.next()?;
    if goals.next().is_some() {
        return None;
    }
    let quantity = quantity.as_u64().filter(|&n| n > 0)?;

    let mut latest = None;
    for event in observation
        .extras
        .iter()
        .filter(|event| event.what == "StageDrops")
    {
        if !three_star_drops(event)
            || !event.details["stage"]["stageCode"]
                .as_str()?
                .eq_ignore_ascii_case(stage)
        {
            return None;
        }
        latest = Some(&event.details);
    }
    // Core reports a cumulative total per Fight, so only read the last snapshot.
    let mut totals = BTreeMap::new();
    for row in latest?["stats"].as_array()? {
        let id = row["itemId"].as_str()?;
        if !id.is_empty()
            && totals
                .insert(id.to_owned(), row["quantity"].as_u64()?)
                .is_some()
        {
            return None;
        }
    }
    (totals.get(item).copied()? >= quantity).then_some(totals)
}

#[derive(Default)]
struct UsedSanity {
    medicine: u64,
    stone: u64,
}
impl UsedSanity {
    fn observe(&mut self, observation: &TaskObservation) {
        for event in observation
            .extras
            .iter()
            .filter(|event| event.what == "UseMedicine")
        {
            match (
                event.details["is_expiring"].as_bool(),
                event.details["count"].as_u64(),
            ) {
                (Some(false), Some(count)) => self.medicine = self.medicine.saturating_add(count),
                (Some(true), _) => {} // These uses are outside Core's ordinary potion limit.
                _ => self.medicine = u64::MAX, // An unknown count must not grant a fresh allowance.
            }
        }
        for event in observation
            .extras
            .iter()
            .filter(|event| event.what == "UseStone")
        {
            self.stone = self.stone.saturating_add(
                event.details["count"]
                    .as_u64()
                    .filter(|count| *count > 0)
                    .unwrap_or(u64::MAX),
            );
        }
    }

    fn remaining(&self, task: &Task, plan: &DailyPlan) -> Vec<(&'static str, Value)> {
        [("medicine", self.medicine), ("stone", self.stone)]
            .into_iter()
            .filter_map(|(field, used)| {
                let limit = plan
                    .core
                    .get("Fight", field)
                    .unwrap_or(&task.params[field])
                    .as_u64()?;
                if used == 0 || limit == 0 || limit >= i32::MAX as u64 && used != u64::MAX {
                    return None;
                }
                // Account for prior uses after applying the user's configured limit.
                Some((field, json!(limit.saturating_sub(used))))
            })
            .collect()
    }
}

pub(crate) fn execute(
    driver: &mut Driver,
    mut task: Task,
    business: &str,
    mut farming: FarmingContinuation,
    plan: &DailyPlan,
    cleared: Option<&BTreeSet<StageKey>>,
) -> Result<(BusinessResult, Vec<String>)> {
    if let Some(reason) = driver.missing_core_patch(&task)? {
        return Ok((
            crate::engine::business(business, BusinessStatus::Failed, reason),
            vec![],
        ));
    }
    let mut result: Option<BusinessResult> = None;
    let mut rounds = vec![];
    let mut used = UsedSanity::default();
    loop {
        let remaining = used.remaining(&task, plan);
        let observation = driver.perform_with_final_params(
            task.clone(),
            business,
            TaskGoal::Fight,
            &remaining,
            &mut |_| {},
        )?;
        let fought = driver
            .reducer
            .result_for_task(observation.registration.task_id)
            .ok_or_else(|| invalid("farming task result missing"))?;
        let drops = (fought.status == BusinessStatus::Succeeded)
            .then(|| reached_goal(&task, &observation))
            .flatten();
        rounds.push(json!({
            "task_id": observation.registration.task_id,
            "stage": task.params["stage"],
            "drops_goal": task.params.get("drops"),
            "target_reached": drops.is_some(),
            "status": fought.status,
        }));
        if let Some(previous) = &mut result {
            let settlements = |result: &BusinessResult| {
                result.details["observed_settlements"]
                    .as_u64()
                    .unwrap_or_default()
            };
            previous.details["observed_settlements"] =
                json!(settlements(previous) + settlements(&fought));
            crate::engine::merge(previous, fought);
        } else {
            result = Some(fought);
        }
        let Some(drops) = drops.filter(|_| !driver.should_yield()) else {
            break;
        };
        driver.check()?;
        let now = driver.now()?;
        let Some(next) = farming.after_drops(drops, &plan.shop_contexts, now, cleared)? else {
            break;
        };
        let goal = next.drop_goal(&plan.shop_contexts, now);
        let unlimited = goal.is_some()
            && plan.shop_contexts.iter().any(|shop| {
                next.activity_key.as_ref() == Some(&shop.key)
                    && shop.recovery_deadline(now).is_some()
            });
        let params = task
            .params
            .as_object_mut()
            .ok_or_else(|| invalid("farming params must be an object"))?;
        params.insert("stage".into(), json!(next.stage));
        if let Some((item, quantity)) = goal {
            params.insert("drops".into(), json!({item: quantity}));
        } else {
            params.remove("drops");
        }
        if unlimited {
            params.insert("medicine".into(), json!(i32::MAX));
        } else if let Some(baseline) = &farming.baseline_medicine {
            params.insert("medicine".into(), baseline.clone());
        } else {
            params.remove("medicine");
        }
        used.observe(&observation);
        if driver.should_yield() {
            break;
        }
    }
    let mut result = result.ok_or_else(|| invalid("farming did not submit a task"))?;
    result.details["farming_rounds"] = json!(rounds);
    Ok((result, farming.garbage_activities()))
}
