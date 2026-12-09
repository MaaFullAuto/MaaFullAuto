//! Full DailyPlan orchestration. Decisions remain in planner-planning; this owns live control.
use crate::{
    BusinessResult, BusinessStatus, ExecutionOutcome, ExecutionStatus, Result, driver::Driver,
    evidence::TaskGoal, invalid, request::ExecutorRequest,
};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    core::{CoreApi, CoreCapabilities, RunReport, TransportOutcome},
    mumu::SessionProbe,
    worker::{Event, TaskKind},
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
pub(crate) fn business(
    id: &str,
    status: BusinessStatus,
    reason: impl Into<String>,
) -> BusinessResult {
    BusinessResult {
        id: id.into(),
        status,
        reason: reason.into(),
        task_ids: vec![],
        evidence: vec![],
        details: json!({}),
    }
}
pub(crate) fn merge(previous: &mut BusinessResult, next: BusinessResult) {
    previous.task_ids.extend(next.task_ids);
    previous.evidence.extend(next.evidence);
    let adverse = |s| match s {
        BusinessStatus::Failed => 4,
        BusinessStatus::Unknown => 3,
        BusinessStatus::Cancelled => 2,
        _ => 0,
    };
    if CoreCapabilities::is_requirement_failure(&next.reason)
        || (!CoreCapabilities::is_requirement_failure(&previous.reason)
            && adverse(next.status) > adverse(previous.status))
    {
        previous.status = next.status;
        previous.reason = next.reason;
    }
}
fn confirmed_refill(observation: &crate::evidence::TaskObservation, stage: &str) -> bool {
    let mut uses = observation
        .extras
        .iter()
        .filter(|event| event.what == "UseMedicine");
    uses.next()
        .is_some_and(|event| event.details["count"].as_u64() == Some(1))
        && uses.next().is_none()
        && observation.extras.iter().any(|event| {
            crate::evidence::three_star_drops(event)
                && event.details["stage"]["stageCode"].as_str() == Some(stage)
        })
}
pub fn execute(
    api: &mut dyn CoreApi,
    request: &ExecutorRequest,
    sessions: &dyn SessionProbe,
    cancel: &Cancellation,
) -> Result<(ExecutionOutcome, RunReport)> {
    execute_observed(api, request, sessions, cancel, &mut |_| {}, &|_, _, _| {
        Err(invalid("executor controller unavailable"))
    })
}
pub(crate) fn execute_observed(
    api: &mut dyn CoreApi,
    request: &ExecutorRequest,
    sessions: &dyn SessionProbe,
    cancel: &Cancellation,
    notice: &mut dyn FnMut(Event),
    ask: &crate::worker::Ask<'_>,
) -> Result<(ExecutionOutcome, RunReport)> {
    request.validate()?;
    let prepared = &request.prepared;
    let plan = &prepared.admitted.plan;
    let spec = &request.spec;
    let mut driver = Driver::connect(api, spec, prepared, sessions, cancel)?;
    driver.set_controller(ask);
    let mut businesses = BTreeMap::<String, BusinessResult>::new();
    let mut extra_ledger = vec![];
    let mut purchased = BTreeSet::new();
    let mut garbage_after_farming = BTreeSet::new();
    let mut navigation_status = BTreeMap::new();
    for phase in &plan.shops {
        navigation_status
            .entry(phase.plan.activity_id.clone())
            .or_insert(phase.plan.navigation_status);
    }
    let mut stages = BTreeMap::<String, BTreeSet<planner_planning::catalog::StageKey>>::new();
    for shop in &plan.shop_contexts {
        stages
            .entry(shop.activity_id.clone())
            .or_default()
            .extend(shop.completed.clone());
    }
    for phase in &plan.shops {
        stages
            .entry(phase.plan.activity_id.clone())
            .or_default()
            .extend(phase.plan.completed.clone());
    }
    let mut rescue_attempted = false;
    let mut error = None;
    let mut interrupted_business = None;
    let mut yielded = false;
    for (index, task) in prepared.tasks.iter().enumerate() {
        if yielded || cancel.should_yield() {
            yielded = true;
            break;
        }
        let attempt = (|| -> Result<()> {
            driver.check()?;
            let id = &task.business_id;
            if id.starts_with("reward:") && businesses.contains_key(id) {
                return Ok(());
            }
            if task.original_type == "Clearance" {
                let clearance = plan
                    .clearance
                    .as_ref()
                    .filter(|clearance| clearance.before_task == Some(index))
                    .ok_or_else(|| invalid("活动推关缺少已接纳的关卡计划"))?;
                notice(Event::TaskChanged {
                    task: Some(TaskKind::ActivityClearance),
                });
                let report =
                    crate::clearance::execute(&mut driver, clearance, &prepared.files, task)?;
                for target in &report.targets {
                    if target.stage.1 && target.outcome == "already_completed_observed" {
                        extra_ledger.push(crate::LedgerEvent::StageCleared {
                            activity_id: clearance.activity_id.clone(),
                            stage_id: target.stage.0.clone(),
                            is_raid: true,
                            script_id: 0,
                            evidence: target.evidence.clone(),
                        });
                    }
                }
                stages
                    .entry(clearance.activity_id.clone())
                    .or_default()
                    .extend(report.completed.clone());
                let complete = clearance.catalog_complete
                    && clearance
                        .required
                        .iter()
                        .all(|stage| report.completed.contains(stage));
                let (status, reason) = match report.stopped_reason.as_deref() {
                    Some("infrast_audit_yield") => {
                        yielded = true;
                        (BusinessStatus::Queued, "infrast_audit_yield")
                    }
                    None if driver.should_yield() && !complete => {
                        yielded = true;
                        (BusinessStatus::Queued, "infrast_audit_yield")
                    }
                    Some(reason @ ("reopen_insufficient_sanity" | "activity_closed")) => {
                        (BusinessStatus::Skipped, reason)
                    }
                    Some(reason) => (
                        if CoreCapabilities::is_requirement_failure(reason)
                            || matches!(
                                reason,
                                "three_consecutive_defeats"
                                    | "explicit_battle_defeat"
                                    | "copilot_non_perfect_victory"
                                    | "no_tutorial_copilot"
                                    | "reopen_battle_defeat"
                                    | "reopen_script_unavailable"
                                    | "raid_script_unavailable"
                            )
                        {
                            BusinessStatus::Failed
                        } else {
                            BusinessStatus::Unknown
                        },
                        reason,
                    ),
                    None if complete => (BusinessStatus::Succeeded, "活动关卡已完成"),
                    None if !clearance.missing_copilots.is_empty() => {
                        (BusinessStatus::Failed, "部分活动关卡缺少可用作业")
                    }
                    None => (BusinessStatus::Unknown, "活动关卡完成情况未能确认"),
                };
                let mut result = business(id, status, reason);
                result.details["dynamic"]["clearance"] = serde_json::to_value(&report)?;
                businesses.insert(id.clone(), result);
                return Ok(());
            }
            let primary = if id.starts_with("reward:") {
                TaskKind::ActivityReward
            } else if plan.tasks[index].annihilation_stage().is_some() {
                TaskKind::Annihilation
            } else {
                TaskKind::from_core(&task.original_type)
            };
            let mut shop_medicine = plan.shop_medicine.get(id).map(String::as_str);
            let mut core_task = task.core.clone();
            let goal = crate::runner::goal_for(prepared, index)?;
            let recipe = goal.shard_recipe().map(crate::evidence::native_recipe_name);
            if let Some(recipe) = recipe {
                if !driver.core_capabilities().originium_shard_recipe() {
                    businesses.insert(
                        id.clone(),
                        business(
                            id,
                            BusinessStatus::Failed,
                            "core_patch_required:originium_shard_recipe",
                        ),
                    );
                    return Ok(());
                }
                core_task
                    .params
                    .as_object_mut()
                    .unwrap()
                    .remove("planner_shard_recipe");
                core_task.params["originium_shard_recipe"] = json!(recipe);
            }
            if let Some(reason) = driver.missing_core_patch(&core_task)? {
                businesses.insert(id.clone(), business(id, BusinessStatus::Failed, reason));
                return Ok(());
            }
            if core_task.name == "Infrast"
                && core_task.params.get("filename").is_some()
                && !driver.accepts_task(&core_task)?
            {
                let reason = format!(
                    "Core 拒绝了基建排班文件中的方案 {}，已跳过基建与加工",
                    plan.core
                        .get("Infrast", "plan_index")
                        .unwrap_or(&core_task.params["plan_index"])
                );
                let mut result = business(id, BusinessStatus::Skipped, reason);
                result.details["infrast_plan_rejected"] = json!(true);
                businesses.insert(id.clone(), result);
                return Ok(());
            }
            let resume = request.dynamic.commerce_resume.get(id);
            let mut details = json!({});
            let mut gated = None;
            let sss_formations: Vec<_> = plan
                .sss
                .iter()
                .filter(|formation| formation.business_id == *id)
                .collect();
            let is_auto_sss = sss_formations
                .iter()
                .any(|f| f.season_id.is_some() || f.proxy);
            if !sss_formations.is_empty() {
                notice(Event::TaskChanged {
                    task: Some(primary),
                });
                if core_task.name != "SSSCopilot" {
                    return Err(invalid("保全编队必须接原生 SSSCopilot"));
                }
                if is_auto_sss {
                    match crate::sss::execute_auto(
                        &mut driver,
                        &sss_formations,
                        &core_task,
                        &prepared.files,
                        id,
                        &mut extra_ledger,
                    ) {
                        Ok(res) => gated = Some(res),
                        Err(error) => {
                            driver.check()?;
                            gated = Some(business(id, BusinessStatus::Unknown, error.to_string()));
                        }
                    }
                } else {
                    let formation = sss_formations[0];
                    let preparation =
                        crate::sss::prepare(&mut driver, formation).and_then(|outcome| {
                            if matches!(outcome, crate::sss::PrepareOutcome::ReadyForCopilot) {
                                crate::sss::attach_native_formation(&mut core_task, formation);
                                if let Some(missing) = driver.missing_core_patch(&core_task)? {
                                    return Err(invalid(missing));
                                }
                                if !driver.accepts_task(&core_task)? {
                                    return Err(invalid("Core 拒绝了保全作业"));
                                }
                            }
                            Ok(outcome)
                        });
                    match preparation {
                        Ok(crate::sss::PrepareOutcome::ReadyForCopilot) => {}
                        Ok(crate::sss::PrepareOutcome::NoTodo) => {
                            gated = Some(business(
                                id,
                                BusinessStatus::Skipped,
                                "终端待办没有保全派驻",
                            ));
                        }
                        Err(error) => {
                            driver.check()?;
                            gated = Some(business(id, BusinessStatus::Unknown, error.to_string()));
                        }
                    }
                }
            }
            for phase in plan.processing.iter().filter(|p| p.before_task == index) {
                notice(Event::TaskChanged {
                    task: Some(TaskKind::Processing),
                });
                match crate::processing::execute(&mut driver, phase, &prepared.files, id) {
                    Ok(report) => {
                        details["processing"] = serde_json::to_value(report)?;
                    }
                    Err(e) => {
                        driver.check()?;
                        gated = Some(business(id, BusinessStatus::Unknown, e.to_string()));
                        break;
                    }
                }
            }
            let farming = plan.farming_continuations.get(id);
            let activity = farming.and_then(|farming| farming.activity_id());
            let completed = activity.and_then(|activity| stages.get(activity));
            let mut rotate_farming = farming.is_some() && activity.is_none();
            if let Some(farming) = farming.filter(|_| activity.is_some())
                && (gated.is_none() || resume.is_some())
            {
                let now = driver.now()?;
                match farming.select(now, completed) {
                    Ok(decision) => {
                        (shop_medicine, rotate_farming) = crate::farming::configure(
                            &mut core_task,
                            &decision,
                            farming,
                            plan,
                            now,
                        )?;
                        details["farming"] = serde_json::to_value(decision)?;
                    }
                    Err(planner_planning::Error::FallbackUnavailable)
                        if plan.core.get("Fight", "stage").is_some() => {}
                    Err(planner_planning::Error::FallbackUnavailable) => {
                        gated = Some(business(
                            id,
                            BusinessStatus::Skipped,
                            "no_farming_stage_available",
                        ));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            let refill_task = shop_medicine.map(|_| core_task.clone());
            if resume.is_none() && gated.is_none() {
                notice(Event::TaskChanged {
                    task: Some(primary),
                });
            }
            let mut result = if let Some(resume) = resume {
                resume.primary.clone()
            } else if let Some(value) = gated {
                value
            } else if task.original_type == "StrongholdProtocol" {
                crate::stronghold::execute(&mut driver, core_task, &plan.core, id)?
            } else if let Some(farming) = farming.filter(|_| rotate_farming) {
                let (result, garbage) = crate::farming::execute(
                    &mut driver,
                    core_task,
                    id,
                    farming.clone(),
                    plan,
                    completed,
                )?;
                garbage_after_farming.extend(garbage);
                yielded |= driver.should_yield();
                result
            } else {
                if let TaskGoal::Reward { marker } = &goal {
                    crate::reward::execute(&mut driver, task.core.clone(), marker, id)?
                } else {
                    if let Some(intent) = plan.orundum.as_ref().filter(|i| i.business_id == *id) {
                        let query =
                            crate::intent::request(&spec.attempt_id, &intent.intent_id, id)?;
                        let reply = driver.ask(
                            crate::worker::Query::Intent(query),
                            std::time::Duration::from_secs(30),
                        )?;
                        if !matches!(reply, crate::worker::Reply::Intent { allowed: true }) {
                            return Err(invalid("intent application denied"));
                        }
                    }
                    let no_medicine = [
                        ("medicine", json!(0)),
                        ("medicine_expire_days", json!(0)),
                        ("stone", json!(0)),
                    ];
                    let recipe_param = recipe.map(|name| [("originium_shard_recipe", json!(name))]);
                    let limits: &[_] = if let Some(recipe_param) = &recipe_param {
                        recipe_param
                    } else if shop_medicine.is_some() {
                        &no_medicine
                    } else {
                        &[]
                    };
                    let observation = driver.perform_with_final_params(
                        core_task,
                        id,
                        goal.clone(),
                        limits,
                        &mut |startup| {
                            notice(Event::Startup { notice: startup });
                        },
                    )?;
                    let mut selected = driver
                        .reducer
                        .result_for_task(observation.registration.task_id)
                        .ok_or_else(|| invalid("primary task result missing"))?;
                    if task.original_type == "Infrast"
                        && selected.status == BusinessStatus::Succeeded
                        && let Some(at) = observation.evidence.last()
                    {
                        let room_confirmed_ms = observation
                            .infrast_room_confirmed_ms()
                            .filter(|&ms| ms > 0 && ms <= at.observed_at_ms);
                        selected.details["infrast_completed_ms"] = json!(at.observed_at_ms);
                        if let Some(ms) = room_confirmed_ms {
                            selected.details["infrast_room_confirmed_ms"] = json!(ms);
                        }
                        notice(Event::InfrastCompleted {
                            business_id: id.clone(),
                            completed_ms: at.observed_at_ms,
                            room_confirmed_ms,
                        });
                    }
                    if crate::driver::completed(&observation)
                        && let TaskGoal::Annihilation { stage } = &goal
                        && observation
                            .annihilation_reason
                            .as_ref()
                            .is_some_and(|(reason, _)| reason == "no_auto_deploy")
                    {
                        if !rescue_attempted
                            && let Some(context) = &plan.annihilation_rescue
                            && (request.dynamic.rescue_on_demand
                                || request.dynamic.rescue_source.is_some())
                        {
                            rescue_attempted = true;
                            let rescue = crate::rescue::execute(
                                &mut driver,
                                context,
                                stage,
                                request.dynamic.rescue_source.as_ref(),
                                &observation,
                                id,
                            )?;
                            if rescue.verified {
                                let retried = driver.perform(task.core.clone(), id, goal)?;
                                selected = driver
                                    .reducer
                                    .result_for_task(retried.registration.task_id)
                                    .ok_or_else(|| {
                                        invalid("post-rescue delegation result missing")
                                    })?;
                            } else if !rescue.attempted {
                                selected.status = BusinessStatus::Failed;
                                selected.reason = rescue.reason.clone();
                            }
                            details["rescue"] = serde_json::to_value(rescue)?;
                        } else {
                            selected.status = BusinessStatus::Failed;
                            selected.reason = "confirmed_no_proxy_rescue_unavailable".into();
                            details["rescue_unavailable"] = json!(true);
                        }
                    }
                    selected
                }
            };
            if resume.is_none() {
                result.details["dynamic"] = details;
            }
            let reopen_fight_finished = resume.is_some_and(|v| v.fight_finished)
                || !result.task_ids.is_empty()
                    && (matches!(
                        result.status,
                        BusinessStatus::Succeeded | BusinessStatus::Skipped
                    ) || result.reason == "explicit_battle_defeat");
            let mut rewards = resume.map(|s| s.rewards.clone()).unwrap_or_default();
            let checkpoint = |result: &BusinessResult, rewards: &BTreeSet<String>| {
                let mut primary = result.clone();
                primary.task_ids.clear(); // IDs belong to the previous Core session.
                let resume = crate::request::CommerceResume {
                    primary,
                    rewards: rewards.clone(),
                    fight_finished: reopen_fight_finished,
                };
                let mut waiting = business(id, BusinessStatus::Queued, "infrast_audit_yield");
                waiting.details["pending_commerce"] = json!(resume);
                waiting
            };
            for phase in plan.shops.iter().filter(|p| p.after_task == index) {
                if purchased.contains(&phase.plan.fingerprint) {
                    continue;
                }
                let mut live_phase = phase.clone();
                live_phase.plan.navigation_status = *navigation_status
                    .get(&phase.plan.activity_id)
                    .unwrap_or(&phase.plan.navigation_status);
                let phase = &live_phase;
                let reopen = planner_planning::activity::is_ss_reopen(&phase.plan.key);
                // Ordinary activity commerce has its own live full-clear/window
                // gate. A missing farming receipt must not suppress that check.
                let allow_navigation = !reopen || reopen_fight_finished;
                let mut can_refill = shop_medicine == Some(phase.plan.activity_id.as_str());
                loop {
                    if driver.should_yield()
                        && matches!(
                            result.status,
                            BusinessStatus::Succeeded | BusinessStatus::Skipped
                        )
                    {
                        businesses.insert(id.clone(), checkpoint(&result, &rewards));
                        yielded = true;
                        return Ok(());
                    }
                    let mut from_missions = false;
                    if allow_navigation
                        && !rewards.contains(&phase.plan.activity_id)
                        && let Some(reward) = &phase.after_fight_reward
                    {
                        notice(Event::TaskChanged {
                            task: Some(TaskKind::ActivityReward),
                        });
                        if reward.marker.activity_id != phase.plan.activity_id {
                            return Err(invalid("after-Fight reward and shop activity differ"));
                        }
                        let reward_id = format!("reward:{}", phase.plan.activity_id);
                        let standalone = prepared
                            .tasks
                            .iter()
                            .any(|reward| reward.business_id == reward_id);
                        let next = crate::reward::execute(
                            &mut driver,
                            planner_runtime::core::Task::new(
                                &reward.task_type,
                                reward.params.clone(),
                            ),
                            &reward.marker,
                            if standalone { &reward_id } else { id },
                        )?;
                        if matches!(
                            next.status,
                            BusinessStatus::Succeeded | BusinessStatus::Skipped
                        ) {
                            rewards.insert(phase.plan.activity_id.clone());
                            from_missions = next.reason != "activity_closed";
                        }
                        result.details[&reward_id] = serde_json::to_value(&next)?;
                        if standalone {
                            match businesses.entry(reward_id) {
                                std::collections::btree_map::Entry::Vacant(entry) => {
                                    entry.insert(next);
                                }
                                std::collections::btree_map::Entry::Occupied(mut entry) => {
                                    let previous = entry.get_mut();
                                    if previous.status == BusinessStatus::Skipped
                                        && next.status == BusinessStatus::Succeeded
                                    {
                                        previous.status = next.status;
                                        previous.reason.clone_from(&next.reason);
                                    }
                                    merge(previous, next);
                                }
                            }
                        } else {
                            merge(&mut result, next);
                        }
                    }
                    if garbage_after_farming.contains(&phase.plan.key) {
                        break;
                    }
                    if driver.should_yield()
                        && matches!(
                            result.status,
                            BusinessStatus::Succeeded | BusinessStatus::Skipped
                        )
                    {
                        businesses.insert(id.clone(), checkpoint(&result, &rewards));
                        yielded = true;
                        return Ok(());
                    }
                    let completed = stages
                        .get(&phase.plan.activity_id)
                        .cloned()
                        .unwrap_or_else(|| phase.plan.completed.clone());
                    notice(Event::TaskChanged {
                        task: Some(TaskKind::ActivityShop),
                    });
                    let report = crate::shop::execute_from(
                        &mut driver,
                        phase,
                        &completed,
                        id,
                        allow_navigation,
                        from_missions,
                    )?;
                    if report.business.reason == "infrast_audit_yield" {
                        businesses.insert(id.clone(), checkpoint(&result, &rewards));
                        yielded = true;
                        return Ok(());
                    }
                    let nav_status = match report.navigation_outcome.as_str() {
                        "succeeded" => Some(planner_planning::shop::NavigationStatus::Succeeded),
                        "failed"
                            if !reopen
                                && phase.plan.navigation_status
                                    == planner_planning::shop::NavigationStatus::Untried =>
                        {
                            Some(planner_planning::shop::NavigationStatus::Disabled)
                        }
                        _ => None,
                    };
                    if report.business.status == BusinessStatus::Succeeded {
                        purchased.insert(phase.plan.fingerprint.clone());
                    }
                    if let Some(status) = nav_status {
                        navigation_status.insert(phase.plan.activity_id.clone(), status);
                        extra_ledger.push(crate::LedgerEvent::ShopNavigation {
                            activity_id: phase.plan.activity_id.clone(),
                            fingerprint: phase.plan.fingerprint.clone(),
                            navigation_revision: phase.plan.navigation_revision.clone(),
                            status,
                            evidence: report.navigation_evidence.clone(),
                        });
                    }
                    result.details[format!("shop:{}", phase.plan.activity_id)] =
                        serde_json::to_value(&report)?;
                    let underfunded = report.business.reason == "insufficient_currency";
                    merge(&mut result, report.business);
                    if !can_refill
                        || !underfunded
                        || !rewards.contains(&phase.plan.activity_id)
                        || !matches!(
                            result.status,
                            BusinessStatus::Succeeded | BusinessStatus::Skipped
                        )
                        || phase.plan.recovery_deadline(driver.now()?).is_none()
                    {
                        break;
                    }
                    if driver.should_yield() {
                        businesses.insert(id.clone(), checkpoint(&result, &rewards));
                        yielded = true;
                        return Ok(());
                    }
                    notice(Event::TaskChanged {
                        task: Some(primary),
                    });
                    let refill_task = refill_task
                        .as_ref()
                        .ok_or_else(|| invalid("activity medicine task missing"))?;
                    let dose = driver.perform_with_final_params(
                        refill_task.clone(),
                        id,
                        TaskGoal::Fight,
                        &[
                            ("medicine", json!(1)),
                            ("medicine_expire_days", json!(0)),
                            ("stone", json!(0)),
                            ("series", json!(0)),
                            ("times", json!(i32::MAX)),
                            ("drops", json!({})),
                        ],
                        &mut |_| {},
                    )?;
                    let fought = driver
                        .reducer
                        .result_for_task(dose.registration.task_id)
                        .ok_or_else(|| invalid("activity medicine result missing"))?;
                    let settled = fought.status == BusinessStatus::Succeeded;
                    if settled && result.status == BusinessStatus::Skipped {
                        result.status = fought.status;
                        result.reason.clone_from(&fought.reason);
                    }
                    let submitted = plan
                        .core
                        .get("Fight", "stage")
                        .unwrap_or(&refill_task.params["stage"]);
                    can_refill = submitted
                        .as_str()
                        .is_some_and(|stage| confirmed_refill(&dose, stage));
                    merge(&mut result, fought);
                    if !settled {
                        break;
                    }
                    rewards.remove(&phase.plan.activity_id);
                }
            }
            let startup_failed =
                task.original_type == "StartUp" && result.status != BusinessStatus::Succeeded;
            businesses.insert(id.clone(), result);
            if startup_failed {
                return Err(invalid(
                    "startup task unverified; remaining tasks not submitted",
                ));
            }
            Ok(())
        })();
        notice(Event::TaskChanged { task: None });
        if let Err(failure) = attempt {
            if mumu_identity_unavailable(&failure) {
                notice(Event::MuMuIdentityUnavailable);
            }
            error = Some(failure.to_string());
            interrupted_business = Some(task.business_id.as_str());
            break;
        }
    }
    let mut status = if error.is_some() {
        if cancel.is_cancelled() {
            ExecutionStatus::Cancelled
        } else if error.as_ref().is_some_and(|s| s.contains("timed out")) {
            ExecutionStatus::TimedOut
        } else {
            ExecutionStatus::RecoveryRequired
        }
    } else if yielded {
        ExecutionStatus::Yielded
    } else {
        ExecutionStatus::Finished
    };
    if driver.reducer.disconnected.is_some() || driver.reducer.connection_failure.is_some() {
        status = ExecutionStatus::Disconnected;
    }
    let transport = match status {
        ExecutionStatus::Cancelled => TransportOutcome::Cancelled,
        ExecutionStatus::TimedOut => TransportOutcome::TimedOut,
        ExecutionStatus::Finished | ExecutionStatus::Yielded => TransportOutcome::ChainsCompleted,
        _ => TransportOutcome::CoreError,
    };
    let (report, reducer) = driver.finish(transport)?;
    let mut disconnected_businesses = BTreeSet::new();
    if reducer.disconnected.is_some() || reducer.connection_failure.is_some() {
        status = ExecutionStatus::Disconnected;
        error = Some("final Core connection/game disconnect evidence".into());
        for state in reducer.tasks() {
            if reducer.disconnected.as_ref().is_some_and(|reference| {
                state
                    .evidence
                    .iter()
                    .any(|value| value.log == reference.log && value.line == reference.line)
            }) {
                disconnected_businesses.insert(state.registration.business_id.clone());
            }
        }
        if reducer.connection_failure.is_some()
            && let Some(state) = reducer
                .tasks()
                .max_by_key(|state| state.registration.task_id)
            && state.chain != crate::evidence::ChainStatus::Completed
        {
            disconnected_businesses.insert(state.registration.business_id.clone());
        }
    }
    if reducer.journal_incomplete {
        status = ExecutionStatus::RecoveryRequired;
        error = Some("final callback journal incomplete or count differs".into());
    }
    for result in businesses.values_mut() {
        for id in &result.task_ids {
            if let Some(final_result) = reducer.result_for_task(*id)
                && result.reason != "infrast_audit_yield"
                && !CoreCapabilities::is_requirement_failure(&result.reason)
                && final_result.status == BusinessStatus::Failed
            {
                result.status = BusinessStatus::Failed;
                result.reason = final_result.reason;
            }
        }
    }
    let mut outcome = reducer.finish(
        &spec.attempt_id,
        status,
        error,
        vec![spec.callbacks.to_string_lossy().into_owned()],
    );
    for mut result in outcome.businesses.drain(..) {
        if prepared
            .tasks
            .iter()
            .any(|task| task.business_id == result.id)
        {
            if let Some(existing) = businesses.get_mut(&result.id) {
                if result.status == BusinessStatus::Unknown
                    && disconnected_businesses.contains(&result.id)
                {
                    existing.status = BusinessStatus::Unknown;
                    existing.reason = result.reason.clone();
                }
                existing.task_ids.extend(result.task_ids);
                existing.task_ids.sort_unstable();
                existing.task_ids.dedup();
                for reference in result.evidence {
                    if !existing
                        .evidence
                        .iter()
                        .any(|r| r.log == reference.log && r.line == reference.line)
                    {
                        existing.evidence.push(reference);
                    }
                }
            } else {
                if interrupted_business == Some(result.id.as_str()) {
                    result.status = BusinessStatus::Unknown;
                    result.reason = if status == ExecutionStatus::Disconnected {
                        "connection_lost_before_business_finished"
                    } else {
                        "interrupted_before_business_finished"
                    }
                    .into();
                }
                businesses.insert(result.id.clone(), result);
            }
        }
    }
    for task in &prepared.tasks {
        businesses
            .entry(task.business_id.clone())
            .or_insert_with(|| {
                business(
                    &task.business_id,
                    if cancel.is_cancelled() {
                        BusinessStatus::Cancelled
                    } else {
                        BusinessStatus::Queued
                    },
                    "not_appended_no_replay_performed",
                )
            });
    }
    for failure in &plan.failures {
        let result = businesses.entry(failure.id.clone()).or_insert_with(|| {
            business(&failure.id, BusinessStatus::Failed, failure.reason.clone())
        });
        result.details["preparation_failure"] =
            json!({"kind":failure.kind,"reason":failure.reason});
        if result.infrast_plan_rejected() {
            continue;
        }
        // A known preparation problem cannot certify the outcome of an action already submitted.
        if !matches!(
            result.status,
            BusinessStatus::Unknown | BusinessStatus::Running
        ) && !(result.status == BusinessStatus::Queued && !result.task_ids.is_empty())
        {
            if result.status != BusinessStatus::Failed {
                result.reason = failure.reason.clone();
            }
            result.status = BusinessStatus::Failed;
        }
    }
    outcome.businesses = businesses.into_values().collect();
    outcome.ledger.extend(extra_ledger);
    if outcome.status == ExecutionStatus::Finished {
        if outcome.businesses.iter().any(|b| {
            matches!(
                b.status,
                BusinessStatus::Unknown | BusinessStatus::Running | BusinessStatus::Queued
            )
        }) {
            outcome.status = ExecutionStatus::RecoveryRequired;
            outcome.reason = Some("required business evidence absent".into());
        } else if outcome
            .businesses
            .iter()
            .any(|b| b.status == BusinessStatus::Failed)
        {
            outcome.status = ExecutionStatus::Failed;
        }
    }
    for result in &outcome.businesses {
        if result.status == BusinessStatus::Unknown
            && !outcome.interrupted_businesses.contains(&result.id)
        {
            outcome.interrupted_businesses.push(result.id.clone());
        }
    }
    Ok((outcome, report))
}

pub(crate) fn mumu_identity_unavailable(error: &crate::Error) -> bool {
    matches!(
        error,
        crate::Error::Runtime(planner_runtime::Error::MuMuIdentityUnavailable { .. })
    )
}
