//! Sequential activity clearance with shared connection and verified formation reuse.
use crate::{
    BusinessStatus, EvidenceRef, Result,
    driver::{Driver, completed, has_node},
    evidence::{CopilotEntry, CopilotObservation, TaskGoal, TaskObservation},
    invalid,
    resources::PreparedTask,
};
use planner_planning::{
    catalog::StageKey,
    clearance::{ClearancePlan, ClearanceTarget, TargetKind},
};
use planner_runtime::core::Task;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TargetResult {
    pub stage: StageKey,
    pub outcome: String,
    pub defeats: u8,
    pub evidence: Vec<EvidenceRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copilot: Option<CopilotObservation>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClearanceReport {
    pub completed: BTreeSet<StageKey>,
    pub targets: Vec<TargetResult>,
    pub stopped_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_raid_copilot: Option<String>,
}
fn in_window(driver: &Driver<'_>, plan: &ClearancePlan) -> Result<bool> {
    Ok((plan.available_from..plan.available_until).contains(&driver.now()?))
}
fn refs(observation: &TaskObservation, node: &str) -> Vec<EvidenceRef> {
    observation
        .nodes
        .iter()
        .filter(|n| n.node.rsplit('@').next() == Some(node))
        .map(|n| n.reference.clone())
        .collect()
}
fn custom(driver: &mut Driver<'_>, entry: &str, business: &str) -> Result<TaskObservation> {
    driver.perform(Task::custom(entry), business, TaskGoal::Ordinary)
}
fn navigate(
    driver: &mut Driver<'_>,
    plan: &ClearancePlan,
    target: &ClearanceTarget,
    zone: &mut Option<String>,
    business: &str,
) -> Result<(Option<String>, Vec<EvidenceRef>)> {
    if !in_window(driver, plan)? {
        return Ok((Some("activity_closed".into()), vec![]));
    }
    if matches!(target.kind, TargetKind::MissingTutorial) {
        return Ok((Some("no_tutorial_copilot".into()), vec![]));
    }
    if zone.as_deref() == Some(&target.zone_id) {
        return Ok((None, vec![]));
    }
    let mut phases = if zone.is_some() {
        vec!["SwitchArea"]
    } else {
        vec!["ToHome", "Terminal", "Activity", "Area"]
    };
    *zone = None;
    let mut evidence = vec![];
    let mut fallback = false;
    let mut index = 0;
    while index < phases.len() {
        let phase = phases[index];
        index += 1;
        let mut entry = format!("{}@{phase}", target.navigation);
        let attempts = if phase == "SwitchArea" { 1 } else { 3 };
        let mut success = false;
        for attempt in 0..attempts {
            driver.check()?;
            if !in_window(driver, plan)? {
                return Ok((Some("activity_closed".into()), evidence));
            }
            let observation = custom(driver, &entry, business)?;
            if has_node(&observation, "Locked") {
                return Ok((Some("locked".into()), refs(&observation, "Locked")));
            }
            if completed(&observation) {
                if matches!(phase, "Area" | "SwitchArea") {
                    if !has_node(&observation, "Map") {
                        break;
                    }
                    evidence.extend(refs(&observation, "Map"));
                }
                success = true;
                break;
            }
            if phase == "Terminal"
                && (has_node(&observation, "TerminalDefault") || has_node(&observation, "Terminal"))
            {
                entry = format!("{}@TerminalReady", target.navigation);
            }
            if attempt + 1 < attempts {
                driver.delay(std::time::Duration::from_secs(1))?;
            }
        }
        if !success {
            if phase == "SwitchArea" && !fallback {
                fallback = true;
                phases = vec!["ToHome", "Terminal", "Activity", "Area"];
                index = 0;
                continue;
            }
            return Ok((Some("navigation_failed".into()), evidence));
        }
    }
    *zone = Some(target.zone_id.clone());
    Ok((None, evidence))
}
fn ordered(observation: &TaskObservation, expected: &[&str]) -> bool {
    let mut index = 0;
    for node in &observation.nodes {
        if expected
            .get(index)
            .is_some_and(|e| node.node.rsplit('@').next() == Some(e))
        {
            index += 1;
        }
    }
    index == expected.len()
}
pub fn execute(
    driver: &mut Driver<'_>,
    plan: &ClearancePlan,
    files: &std::collections::BTreeMap<String, std::path::PathBuf>,
    task: &PreparedTask,
) -> Result<ClearanceReport> {
    if let Some(owned) = &plan.reopen_operators {
        return execute_reopen(driver, plan, owned, task);
    }
    let business = task.business_id.as_str();
    let mut report = ClearanceReport {
        completed: plan.completed.clone(),
        targets: vec![],
        stopped_reason: None,
        missing_raid_copilot: None,
    };
    let mut zone = None;
    let mut formation: Option<String> = None;
    let mut pending: Option<StageKey> = None;
    for target in &plan.targets {
        let key = (target.target.stage_id.clone(), target.target.is_raid);
        if report.completed.contains(&key) {
            report.targets.push(TargetResult {
                stage: key,
                outcome: "already_completed".into(),
                defeats: 0,
                evidence: vec![],
                copilot: None,
            });
            continue;
        }
        let mut defeats = 0;
        let mut evidence = vec![];
        loop {
            driver.check()?;
            if driver.should_yield() {
                report.stopped_reason = Some("infrast_audit_yield".into());
                return Ok(report);
            }
            if matches!(target.kind, TargetKind::TailStory)
                && target
                    .prerequisites
                    .iter()
                    .any(|k| !report.completed.contains(k))
            {
                report.stopped_reason = Some("prerequisites_unconfirmed".into());
                return Ok(report);
            }
            if let Some(previous) = pending.take() {
                if previous != key {
                    report.stopped_reason = Some("settlement_exit_failed".into());
                    return Ok(report);
                }
                let observation = custom(driver, "Copilot@ClickCornerUntilStartButton", business)?;
                if !completed(&observation)
                    || !["BattleStartPreFlag", "BattleStartPreFlag-Return"]
                        .iter()
                        .any(|n| has_node(&observation, n))
                {
                    report.stopped_reason = Some("settlement_exit_failed".into());
                    return Ok(report);
                }
                evidence.extend(observation.nodes.iter().map(|n| n.reference.clone()));
            } else {
                let (failure, refs) = navigate(driver, plan, target, &mut zone, business)?;
                evidence.extend(refs);
                if let Some(reason) = failure {
                    report.stopped_reason = Some(reason);
                    return Ok(report);
                }
            }
            if !in_window(driver, plan)? {
                report.stopped_reason = Some("activity_closed".into());
                return Ok(report);
            }
            if matches!(target.kind, TargetKind::TailStory) {
                formation = None;
                zone = None;
                let observation = driver.perform(
                    Task::custom(&format!("{}@PlotBegin", target.navigation)),
                    business,
                    TaskGoal::Story {
                        activity_id: plan.activity_id.clone(),
                        stage_id: key.0.clone(),
                        navigation: target.navigation.clone(),
                    },
                )?;
                if !completed(&observation)
                    || !has_node(&observation, "PlotPanel")
                    || !ordered(
                        &observation,
                        &[
                            "BattleStartPlot",
                            "SkipBattlePlotConfirm",
                            "EndOfPlot",
                            "PlotReturned",
                        ],
                    )
                {
                    report.stopped_reason = Some("story_unverified".into());
                    return Ok(report);
                }
                evidence.extend(observation.nodes.iter().map(|n| n.reference.clone()));
                report.completed.insert(key.clone());
                report.targets.push(TargetResult {
                    stage: key.clone(),
                    outcome: "completed".into(),
                    defeats,
                    evidence,
                    copilot: None,
                });
                break;
            }
            if key.1 && defeats == 0 {
                let (status, proof) = crate::raid::observe(driver, target, business)?;
                if !in_window(driver, plan)? {
                    report.stopped_reason = Some("activity_closed".into());
                    return Ok(report);
                }
                evidence.extend(proof);
                match status {
                    crate::raid::Completion::Completed => {
                        report.completed.insert(key.clone());
                        report.targets.push(TargetResult {
                            stage: key.clone(),
                            outcome: "already_completed_observed".into(),
                            defeats: 0,
                            evidence,
                            copilot: None,
                        });
                        break;
                    }
                    crate::raid::Completion::Unknown => {
                        let waiting_for_set = matches!(target.kind, TargetKind::RaidProbe)
                            && plan.missing_copilots.iter().any(|job| job.stage == key);
                        report.stopped_reason = Some(
                            if waiting_for_set {
                                "raid_probe_unverified"
                            } else {
                                "raid_completion_unverified"
                            }
                            .into(),
                        );
                        return Ok(report);
                    }
                    crate::raid::Completion::Incomplete => {}
                }
            }
            if target.filename.is_none() {
                report.stopped_reason = Some("raid_script_unavailable".into());
                report.missing_raid_copilot = Some(target.target.code.clone());
                report.targets.push(TargetResult {
                    stage: key,
                    outcome: "raid_script_unavailable".into(),
                    defeats,
                    evidence,
                    copilot: None,
                });
                return Ok(report);
            }
            if let Some(reason) =
                driver.missing_core_patch(&Task::new("Copilot", serde_json::json!({})))?
            {
                report.stopped_reason = Some(reason.into());
                return Ok(report);
            }
            let filename = target
                .filename
                .as_deref()
                .and_then(|f| f.strip_prefix("@file:"))
                .and_then(|f| files.get(f))
                .ok_or_else(|| invalid("clearance script attachment missing"))?
                .to_str()
                .ok_or_else(|| invalid("script path encoding"))?;
            let with_formation =
                target.formation_group.is_none() || target.formation_group != formation;
            formation = None;
            let observation = battle(
                driver,
                plan,
                target,
                business,
                filename,
                target.target.script_id,
                with_formation,
            )?;
            let entry = observation
                .copilot
                .first()
                .ok_or_else(|| invalid("Copilot observation missing"))?;
            evidence.extend(entry.evidence.clone());
            let patched = driver.core_capabilities().copilot_battle_result();
            if patched || entry.outcome == BusinessStatus::Succeeded {
                let outcome = match entry.outcome {
                    BusinessStatus::Succeeded => {
                        formation = target.formation_group.clone();
                        report.completed.insert(key.clone());
                        "completed"
                    }
                    BusinessStatus::Failed => {
                        report.stopped_reason = Some(entry.reason.clone());
                        "failed"
                    }
                    _ => {
                        report.stopped_reason = Some("battle_unknown".into());
                        "battle_unknown"
                    }
                };
                report.targets.push(TargetResult {
                    stage: key.clone(),
                    outcome: outcome.into(),
                    defeats: if patched { entry.defeats() } else { defeats },
                    evidence,
                    copilot: patched.then(|| entry.clone()),
                });
                if report.stopped_reason.is_some() {
                    return Ok(report);
                }
                break;
            }
            let failed = if entry.outcome == BusinessStatus::Failed {
                true
            } else {
                let probe = custom(
                    driver,
                    &format!("{}@NonPerfect", target.navigation),
                    business,
                )?;
                evidence.extend(refs(&probe, "NonPerfect"));
                has_node(&probe, "NonPerfect")
            };
            if !failed {
                report.stopped_reason = Some("battle_unknown".into());
                return Ok(report);
            }
            defeats += 1;
            if defeats == 3 {
                report.targets.push(TargetResult {
                    stage: key.clone(),
                    outcome: "failed".into(),
                    defeats,
                    evidence,
                    copilot: None,
                });
                report.stopped_reason = Some("three_consecutive_defeats".into());
                return Ok(report);
            }
            pending = Some(key.clone());
        }
    }
    Ok(report)
}

/// The submitted list entry and its expected settlement refer to the same live file and stage.
fn battle(
    driver: &mut Driver<'_>,
    plan: &ClearancePlan,
    target: &ClearanceTarget,
    business: &str,
    filename: &str,
    script_id: u64,
    formation: bool,
) -> Result<TaskObservation> {
    let stage = &target.target;
    let entries = vec![CopilotEntry {
        entry_id: 0,
        filename: filename.into(),
        script_stage_id: target.script_stage_id.clone(),
        game_stage_id: stage.game_stage_id.clone(),
        code: stage.code.clone(),
        is_raid: stage.is_raid,
        script_id,
        activity_id: Some(plan.activity_id.clone()),
        ledger_stage_id: stage.stage_id.clone(),
    }];
    let goal = if plan.reopen_operators.is_some() {
        TaskGoal::ReopenCopilot {
            entries,
            window: (plan.available_from, plan.available_until),
        }
    } else {
        TaskGoal::Copilot { entries }
    };
    let result_params = [
        ("auto_restart", serde_json::json!(true)),
        ("auto_restart_times", serde_json::json!(3)),
        ("wait_for_result", serde_json::json!(true)),
    ];
    let final_params: &[_] = if driver.core_capabilities().copilot_auto_restart() {
        &result_params
    } else {
        &[]
    };
    driver.perform_with_final_params(
        Task::activity_copilot(filename, &stage.code, stage.is_raid, formation),
        business,
        goal,
        final_params,
        &mut |_| {},
    )
}

fn execute_reopen(
    driver: &mut Driver<'_>,
    plan: &ClearancePlan,
    owned: &BTreeSet<String>,
    task: &PreparedTask,
) -> Result<ClearanceReport> {
    let business = task.business_id.as_str();
    let mut proxy = task.core.reopen_proxy();
    if let Some(policy) = &plan.reopen_proxy_medicine {
        if let Some(limit) = policy.limit {
            proxy.params["medicine"] = serde_json::json!(limit);
        } else {
            proxy.params.as_object_mut().unwrap().remove("medicine");
        }
    }
    let mut report = ClearanceReport {
        completed: plan.completed.clone(),
        targets: vec![],
        stopped_reason: None,
        missing_raid_copilot: None,
    };
    let mut zone = None;
    for (index, target) in plan.targets.iter().enumerate() {
        if driver.should_yield() {
            report.stopped_reason = Some("infrast_audit_yield".into());
            return Ok(report);
        }
        driver.check()?;
        let stage = &target.target;
        let key = (stage.stage_id.clone(), stage.is_raid);
        if report.completed.contains(&key) {
            continue;
        }
        if !matches!(
            target.kind,
            TargetKind::ReopenProxy | TargetKind::ReopenRaid
        ) || matches!(target.kind, TargetKind::ReopenRaid) != stage.is_raid
            || !plan.required.contains(&key)
        {
            return Err(invalid("reopen action differs from accepted scope"));
        }
        let (failure, evidence) = navigate(driver, plan, target, &mut zone, business)?;
        report.targets.push(TargetResult {
            stage: key.clone(),
            outcome: String::new(),
            defeats: 0,
            evidence,
            copilot: None,
        });
        let current = report.targets.last_mut().unwrap();
        if let Some(reason) = failure {
            report.stopped_reason = Some(reason);
            break;
        }
        // A rerun objective requires a victory during this rerun. Historical white
        // raid badges must not skip EX-8's repeat battle.
        let mut result = None;
        if !stage.is_raid {
            let probe = custom(
                driver,
                &format!("{}@StageNavigationBegin", target.navigation),
                business,
            )?;
            let confirmed = probe.nodes.iter().any(|node| {
                node.node.rsplit('@').next() == Some("ClickedCorrectStage")
                    && node
                        .result
                        .as_ref()
                        .and_then(|result| result["text"].as_str())
                        == Some(&stage.code)
            });
            current.evidence.extend(refs(&probe, "ClickedCorrectStage"));
            if !confirmed || !completed(&probe) {
                current.evidence.extend(probe.evidence);
                report.stopped_reason = Some("reopen_stage_unverified".into());
                break;
            }
            // The last observation is authoritative after any attempt to enable the proxy.
            match probe
                .nodes
                .last()
                .map(|node| node.node.rsplit('@').next().unwrap_or(""))
            {
                Some("UsePrtsSuccessCheck") => {
                    if !in_window(driver, plan)? {
                        report.stopped_reason = Some("activity_closed".into());
                        break;
                    }
                    let battle = driver.perform(
                        proxy.clone(),
                        business,
                        TaskGoal::ReopenProxy {
                            activity_id: plan.activity_id.clone(),
                            stage_id: stage.stage_id.clone(),
                            code: stage.code.clone(),
                            window: (plan.available_from, plan.available_until),
                        },
                    )?;
                    result = Some(
                        driver
                            .reducer
                            .result_for_task(battle.registration.task_id)
                            .ok_or_else(|| invalid("reopen proxy observation missing"))?,
                    );
                }
                Some("NoProxy" | "NoProxyAlt") => {
                    current.evidence.extend(refs(&probe, "NoProxy"));
                    current.evidence.extend(refs(&probe, "NoProxyAlt"));
                }
                _ => {
                    report.stopped_reason = Some("reopen_proxy_unverified".into());
                    break;
                }
            }
        }
        if result.is_none() {
            if let Some(reason) =
                driver.missing_core_patch(&Task::new("Copilot", serde_json::json!({})))?
            {
                report.stopped_reason = Some(reason.into());
                break;
            }
            let Some((script, support)) =
                driver.reopen_script(index, &target.script_stage_id, stage.is_raid)?
            else {
                report.stopped_reason = Some("reopen_script_unavailable".into());
                break;
            };
            use planner_planning::copilot::{resolve_formation, script_modes};
            script.validate()?;
            if script.document["stage_name"].as_str() != Some(target.script_stage_id.as_str())
                || !script_modes(&script.document)?.contains(&stage.is_raid)
                || support != 0
                || resolve_formation(
                    &script.document,
                    plan.operator_roster
                        .as_ref()
                        .map(|r| r as &dyn planner_planning::copilot::OperatorEligibility)
                        .unwrap_or(owned),
                    0,
                )
                .is_err()
            {
                return Err(invalid(
                    "reopen script differs from the planned stage, difficulty or roster",
                ));
            }
            if !in_window(driver, plan)? {
                report.stopped_reason = Some("activity_closed".into());
                break;
            }
            if !stage.is_raid {
                let (failure, evidence) = navigate(driver, plan, target, &mut zone, business)?;
                current.evidence.extend(evidence);
                if let Some(reason) = failure {
                    report.stopped_reason = Some(reason);
                    break;
                }
            }
            let files = driver.install_phase(
                &format!("reopen-script-{index}"),
                &Default::default(),
                &std::collections::BTreeMap::from([(
                    "script.json".into(),
                    planner_planning::daily::Attachment::Json(script.document),
                )]),
            )?;
            let file = files["script.json"]
                .to_str()
                .ok_or_else(|| invalid("script path encoding"))?;
            let battle = battle(driver, plan, target, business, file, script.id, true)?;
            if driver.core_capabilities().copilot_battle_result() {
                current.copilot = battle.copilot.first().cloned();
                current.defeats = current
                    .copilot
                    .as_ref()
                    .map_or(0, CopilotObservation::defeats);
            }
            result = driver.reducer.result_for_task(battle.registration.task_id);
        }
        let result = result.ok_or_else(|| invalid("reopen battle observation missing"))?;
        current.evidence.extend(result.evidence);
        match result.status {
            BusinessStatus::Succeeded => {
                report.completed.insert(key);
                current.outcome = "completed".into();
            }
            _ => {
                if current.copilot.is_none() {
                    current.defeats = u8::from(result.reason == "explicit_battle_defeat");
                }
                report.stopped_reason = Some(
                    match result.reason.as_str() {
                        "explicit_battle_defeat" => "reopen_battle_defeat",
                        "copilot_non_perfect_victory" => "copilot_non_perfect_victory",
                        "insufficient_sanity_without_settlement" => "reopen_insufficient_sanity",
                        _ => "battle_unknown",
                    }
                    .into(),
                );
                break;
            }
        }
    }
    if let (Some(reason), Some(target)) = (&report.stopped_reason, report.targets.last_mut()) {
        target.outcome.clone_from(reason);
    }
    Ok(report)
}
