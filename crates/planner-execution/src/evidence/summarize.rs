use super::reducer::{leaf, observed_seconds};
use super::*;
pub(super) fn rect(value: Option<&Value>) -> Option<[u32; 4]> {
    let a = value?.as_array()?;
    if a.len() != 4 {
        return None;
    }
    Some([
        u32::try_from(a[0].as_u64()?).ok()?,
        u32::try_from(a[1].as_u64()?).ok()?,
        u32::try_from(a[2].as_u64()?).ok()?,
        u32::try_from(a[3].as_u64()?).ok()?,
    ])
}
fn has_node(state: &TaskObservation, name: &str) -> bool {
    state.nodes.iter().any(|n| leaf(&n.node) == name)
}
fn ordered_nodes(state: &TaskObservation, expected: &[&str]) -> bool {
    let mut index = 0;
    for node in &state.nodes {
        if expected
            .get(index)
            .is_some_and(|name| leaf(&node.node) == *name)
        {
            index += 1;
        }
    }
    index == expected.len()
}

fn stage_drops(event: &ExtraObservation) -> bool {
    let stage = &event.details["stage"];
    event.subtask == "StageDropsTask"
        && event.what == "StageDrops"
        && matches!(event.details["stars"].as_u64(), Some(1..=3))
        && event
            .details
            .get("cur_times")
            .is_none_or(|count| count.as_u64().is_some_and(|times| times > 0))
        && stage["stageCode"]
            .as_str()
            .is_some_and(|code| !code.is_empty())
        && stage["stageId"].as_str().is_some_and(|id| !id.is_empty())
        && event.details["drops"].is_array()
}

pub(crate) fn three_star_drops(event: &ExtraObservation) -> bool {
    stage_drops(event) && event.details["stars"] == 3
}

fn record_fight_stop(state: &TaskObservation, result: &mut BusinessResult, chain_ok: bool) -> bool {
    let Some(stop) = state
        .extras
        .iter()
        .rev()
        .find(|event| event.what == "FightStopped")
    else {
        return false;
    };
    result.details["fight_stop_reason"] = stop.details["reason"].clone();
    result.details["fight_stop"] = stop.details.clone();
    result.evidence.push(stop.reference.clone());
    let (status, reason) = match stop.details["reason"].as_str() {
        Some("defeat") => (BusinessStatus::Failed, "explicit_battle_defeat"),
        Some("offline") => (BusinessStatus::Failed, "fight_offline"),
        Some("insufficient_sanity")
            if chain_ok
                && stop.details["times_finished"] == 0
                && !state.extras.iter().any(|event| event.what == "StageDrops") =>
        {
            (
                BusinessStatus::Skipped,
                "insufficient_sanity_without_settlement",
            )
        }
        _ => return false,
    };
    result.status = status;
    result.reason = reason.into();
    true
}

fn verify_shard_recipe(state: &TaskObservation, result: &mut BusinessResult) -> bool {
    let Some(recipe) = state
        .registration
        .goal
        .shard_recipe()
        .map(native_recipe_name)
    else {
        return true;
    };
    let mut selected = false;
    let mut failed = false;
    for event in &state.extras {
        match event.what.as_str() {
            "OriginiumShardRecipeSelected" => selected |= event.details["recipe"] == recipe,
            "OriginiumShardRecipeFailed" => failed = true,
            _ => continue,
        }
        result.evidence.push(event.reference.clone());
    }
    let verified = selected && !failed;
    result.details["originium_shard_recipe"] = json!(recipe);
    result.details["originium_shard_recipe_verified"] = json!(verified);
    if state.started && !verified {
        result.status = BusinessStatus::Failed;
        result.reason = "explicit_shard_recipe_not_verified".into();
    }
    verified
}

pub(super) fn summarize(state: &TaskObservation) -> (BusinessResult, Vec<LedgerEvent>) {
    let mut evidence = state.evidence.clone();
    evidence.extend(state.nodes.iter().map(|n| n.reference.clone()));
    let mut result = BusinessResult {
        id: state.registration.business_id.clone(),
        status: BusinessStatus::Unknown,
        reason: "missing_business_evidence".into(),
        task_ids: vec![state.registration.task_id],
        evidence,
        details: json!({"chain_status":state.chain,"subtask_errors":state.subtask_errors}),
    };
    let mut ledger = vec![];
    let chain_ok = state.started && state.chain == ChainStatus::Completed;
    let fight_stopped =
        state.registration.core_type == "Fight" && record_fight_stop(state, &mut result, chain_ok);
    let recipe_verified = verify_shard_recipe(state, &mut result);
    match &state.registration.goal {
        TaskGoal::Ordinary | TaskGoal::CreditFight => {
            if state.registration.core_type == "Mall"
                && let Some(visit) = state
                    .nodes
                    .iter()
                    .rev()
                    .find(|node| node.node == "VisitLimited")
            {
                ledger.push(LedgerEvent::FriendVisitCompleted {
                    observed_at_ms: visit.reference.observed_at_ms,
                    evidence: vec![visit.reference.clone()],
                });
            }
            if matches!(state.registration.goal, TaskGoal::CreditFight)
                && let Some(settlement) = state
                    .nodes
                    .iter()
                    .find(|node| leaf(&node.node) == "StageDrops-Stars-3")
                && !has_node(state, "FightMissionFailed")
            {
                ledger.push(LedgerEvent::CreditFightCompleted {
                    observed_at_ms: settlement.reference.observed_at_ms,
                    evidence: vec![settlement.reference.clone()],
                });
            }

            if chain_ok {
                result.status = BusinessStatus::Succeeded;
                result.reason = "registered_task_chain_completed".into();
            } else if state.chain == ChainStatus::Error {
                result.status = BusinessStatus::Failed;
                result.reason = "core_task_error".into();
            }
        }
        TaskGoal::Sss => {
            if chain_ok
                && let Some(pass) = state
                    .extras
                    .iter()
                    .find(|event| event.what == "SSSGamePass")
            {
                result.status = BusinessStatus::Succeeded;
                result.reason = "sss_game_pass".into();
                result.evidence.push(pass.reference.clone());
            }
        }
        TaskGoal::StrongholdBadge { attempts } => {
            let settlement = state
                .extras
                .iter()
                .rev()
                .find(|event| event.what == "StrongholdSettlement");
            let target_met = settlement.is_some_and(|event| {
                event.details["cleared"] == true
                    && event.details["total"].as_u64().is_some_and(|total| {
                        total > 0
                            && event.details["progress"]
                                .as_u64()
                                .is_some_and(|progress| progress >= total)
                    })
            });
            let strategies_done = state
                .extras
                .iter()
                .find(|event| event.what == "StrongholdStrategiesCompleted");
            if chain_ok && (target_met || strategies_done.is_some()) {
                result.status = BusinessStatus::Succeeded;
                result.reason = "stronghold_target_reached".into();
                result
                    .evidence
                    .extend(strategies_done.map(|event| event.reference.clone()));
            } else if state.chain == ChainStatus::Error
                || chain_ok
                    && *attempts > 0
                    && settlement.is_some_and(|event| {
                        event.details["attempted"]
                            .as_u64()
                            .is_some_and(|actual| actual >= *attempts)
                    })
            {
                result.status = BusinessStatus::Failed;
                result.reason = "stronghold_target_not_reached".into();
            }
            if let Some(event) = settlement {
                result.details["settlement"] = event.details.clone();
                result.evidence.push(event.reference.clone());
            }
        }
        TaskGoal::ReopenProxy {
            activity_id,
            stage_id,
            code,
            window,
        } => {
            let drops: Vec<_> = state
                .extras
                .iter()
                .filter(|event| event.what == "StageDrops")
                .collect();
            if !fight_stopped
                && chain_ok
                && let [event] = drops.as_slice()
                && three_star_drops(event)
                && event
                    .details
                    .get("cur_times")
                    .is_none_or(|n| n.as_u64() == Some(1))
                && event.details["stage"]["stageCode"].as_str() == Some(code)
                && event.details["stage"]["stageId"]
                    .as_str()
                    .is_some_and(|id| {
                        id == stage_id || id.strip_suffix("_rep") == Some(stage_id.as_str())
                    })
                && (window.0..window.1).contains(&observed_seconds(&event.reference))
            {
                result.status = BusinessStatus::Succeeded;
                result.reason = "reopen_proxy_stage_settlement_verified".into();
                result.evidence.push(event.reference.clone());
                ledger.push(LedgerEvent::ReopenStageCompleted {
                    activity_id: activity_id.clone(),
                    stage_id: stage_id.clone(),
                    is_raid: false,
                    available_from: window.0,
                    available_until: window.1,
                    evidence: vec![event.reference.clone()],
                });
                ledger.push(LedgerEvent::ProxyStageCleared {
                    activity_id: activity_id.clone(),
                    stage_id: stage_id.clone(),
                    evidence: vec![event.reference.clone()],
                });
            }
        }
        TaskGoal::Fight => {
            let drops = state.extras.iter().filter(|event| stage_drops(event));
            let mut settlements = 0;
            for event in drops {
                settlements += 1;
                result.evidence.push(event.reference.clone());
            }
            result.details["observed_settlements"] = json!(settlements);
            if !fight_stopped && chain_ok && settlements > 0 {
                result.status = BusinessStatus::Succeeded;
                result.reason = "farming_chain_and_battle_settlement_verified".into();
            }
        }
        TaskGoal::Copilot { .. }
        | TaskGoal::SingleCopilot { .. }
        | TaskGoal::ReopenCopilot { .. } => {
            result.details["entries"] = serde_json::to_value(&state.copilot).unwrap();
            if !state.copilot.is_empty()
                && state
                    .copilot
                    .iter()
                    .all(|e| e.outcome == BusinessStatus::Succeeded)
            {
                result.status = BusinessStatus::Succeeded;
                result.reason = "all_registered_entries_have_settlement_evidence".into();
            } else if let Some(failed) = state
                .copilot
                .iter()
                .find(|entry| entry.outcome == BusinessStatus::Failed)
            {
                result.status = BusinessStatus::Failed;
                result.reason = if failed.reason == "battle_failed" {
                    "explicit_battle_defeat".into()
                } else {
                    failed.reason.clone()
                };
            }
            for entry in &state.copilot {
                result.evidence.extend(entry.evidence.iter().cloned());
                if entry.outcome == BusinessStatus::Succeeded
                    && let Some(activity) = &entry.entry.activity_id
                {
                    if let TaskGoal::ReopenCopilot { window, .. } = state.registration.goal {
                        if entry
                            .evidence
                            .iter()
                            .any(|proof| !(window.0..window.1).contains(&observed_seconds(proof)))
                        {
                            continue;
                        }
                        ledger.push(LedgerEvent::ReopenStageCompleted {
                            activity_id: activity.clone(),
                            stage_id: entry.entry.ledger_stage_id.clone(),
                            is_raid: entry.entry.is_raid,
                            available_from: window.0,
                            available_until: window.1,
                            evidence: entry.evidence.clone(),
                        });
                    }
                    ledger.push(LedgerEvent::StageCleared {
                        activity_id: activity.clone(),
                        stage_id: entry.entry.ledger_stage_id.clone(),
                        is_raid: entry.entry.is_raid,
                        script_id: entry.entry.script_id,
                        evidence: entry.evidence.clone(),
                    });
                }
            }
        }
        TaskGoal::Reward { marker } => {
            let refs: Vec<_> = state.nodes.iter().map(|n| n.reference.clone()).collect();
            let at = refs.last().map(observed_seconds).unwrap_or(i64::MIN);
            let outcome = if (marker.available_from..marker.available_until).contains(&at) {
                state.reward_outcome
            } else {
                RewardOutcome::Unknown
            };
            result.details["reward_outcome"] = json!(outcome);
            if outcome != RewardOutcome::Unknown {
                result.status = if outcome == RewardOutcome::Collected {
                    BusinessStatus::Succeeded
                } else {
                    BusinessStatus::Skipped
                };
                result.reason = match outcome {
                    RewardOutcome::Collected => "claim_and_receipt_verified",
                    RewardOutcome::NoClaim => "claim_button_absent",
                    RewardOutcome::Locked => "reward_locked",
                    RewardOutcome::Incomplete => "missions_incomplete",
                    _ => "unknown",
                }
                .into();
                ledger.push(LedgerEvent::RewardObserved {
                    activity_id: marker.activity_id.clone(),
                    outcome,
                    claim_roi_key: marker.claim_roi_key.clone(),
                    claim_roi: if state.reward_controls {
                        state.claim_roi
                    } else {
                        None
                    },
                    evidence: refs,
                });
            }
        }
        TaskGoal::Shop { plan } => {
            if let Some(event) = state.shop.summarize(plan, chain_ok, &mut result) {
                ledger.push(event);
            }
        }
        TaskGoal::InfrastRecipe { .. } => {
            if chain_ok && recipe_verified {
                result.status = BusinessStatus::Succeeded;
                result.reason = "explicit_shard_recipe_verified".into();
            }
        }
        TaskGoal::Production { intent } => {
            if let Some(evidence) = state
                .production_confirmed
                .as_ref()
                .filter(|_| recipe_verified)
            {
                if chain_ok {
                    result.status = BusinessStatus::Succeeded;
                }
                result.reason = "all_six_room_products_verified".into();
                let mut evidence = evidence.clone();
                if intent.recipe.is_some() {
                    evidence.extend(
                        state
                            .extras
                            .iter()
                            .filter(|event| event.what == "OriginiumShardRecipeSelected")
                            .map(|event| event.reference.clone()),
                    );
                }
                ledger.push(LedgerEvent::ProductionApplied {
                    intent_id: intent.intent_id.clone(),
                    business_id: intent.business_id.clone(),
                    targets: intent.targets.clone(),
                    evidence,
                });
            }
        }
        TaskGoal::Annihilation { stage } => {
            if let Some((current, total, reference)) = &state.weekly {
                // A completed Core batch may stop at its times/sanity limit
                // before the weekly quota is full. Those are separate facts.
                if !fight_stopped {
                    if chain_ok {
                        result.status = BusinessStatus::Succeeded;
                    }
                    result.reason = "weekly_quota".into();
                }
                result.details["quota_met"] = json!(current == total);
                result.details["current"] = json!(current);
                result.details["total"] = json!(total);
                ledger.push(LedgerEvent::WeeklyQuota {
                    stage: stage.clone(),
                    current: *current,
                    total: *total,
                    observed_at_ms: reference.observed_at_ms,
                    evidence: vec![reference.clone()],
                });
            } else if !fight_stopped && let Some((reason, _)) = &state.annihilation_reason {
                result.status = if matches!(
                    reason.as_str(),
                    "delegation_unavailable" | "insufficient_sanity"
                ) {
                    BusinessStatus::Skipped
                } else {
                    BusinessStatus::Unknown
                };
                result.reason = reason.clone();
                result.details["copilot_required"] = json!(reason == "no_auto_deploy");
            } else if state.registration.core_type == "Fight" && chain_ok {
                result.status = BusinessStatus::Succeeded;
                result.reason = "registered_task_chain_completed".into();
            }
        }
        TaskGoal::Nodes { all, any } => {
            if chain_ok
                && all.iter().all(|n| has_node(state, n))
                && (any.is_empty() || any.iter().any(|n| has_node(state, n)))
            {
                result.status = BusinessStatus::Succeeded;
                result.reason = "required_nodes_verified".into();
            }
        }
        TaskGoal::Story {
            activity_id,
            stage_id,
            ..
        } => {
            if chain_ok
                && has_node(state, "PlotPanel")
                && ordered_nodes(
                    state,
                    &[
                        "BattleStartPlot",
                        "SkipBattlePlotConfirm",
                        "EndOfPlot",
                        "PlotReturned",
                    ],
                )
            {
                result.status = BusinessStatus::Succeeded;
                result.reason = "story_viewing_and_return_verified".into();
                ledger.push(LedgerEvent::StoryViewed {
                    activity_id: activity_id.clone(),
                    stage_id: stage_id.clone(),
                    evidence: state.nodes.iter().map(|n| n.reference.clone()).collect(),
                });
            }
        }
        TaskGoal::Craft {
            operator,
            item_id,
            quantity,
        } => {
            if *quantity >= 1 && chain_ok && ordered_nodes(state, &["Start", "Obtain", "Workshop"])
            {
                result.status = BusinessStatus::Succeeded;
                result.reason = if *quantity == 1 {
                    "single_craft_output_verified"
                } else {
                    "batch_craft_output_verified"
                }
                .into();
                ledger.push(LedgerEvent::Processed {
                    business_id: result.id.clone(),
                    operator: operator.clone(),
                    item_id: item_id.clone(),
                    quantity: *quantity,
                    evidence: state.nodes.iter().map(|n| n.reference.clone()).collect(),
                });
            } else if has_node(state, "LowMood")
                || has_node(state, "Unavailable")
                || has_node(state, "NoOperator")
                || has_node(state, "Locked")
            {
                result.status = BusinessStatus::Skipped;
                result.reason = if has_node(state, "LowMood") {
                    "low_mood"
                } else if has_node(state, "Locked") {
                    "recipe_locked"
                } else {
                    "materials_or_operator_unavailable"
                }
                .into();
            }
        }
    }
    if state.chain == ChainStatus::Error && result.status != BusinessStatus::Failed {
        let verified = result.status == BusinessStatus::Succeeded;
        result.status = BusinessStatus::Failed;
        result.reason = if verified {
            "core_task_error_after_verified_business_fact"
        } else {
            "core_task_error_without_business_completion"
        }
        .into();
    }
    if result.status == BusinessStatus::Succeeded
        && state.registration.core_type == "StartUp"
        && ![
            "StartUp",
            "StartAtHome",
            "Home",
            "ToggleSettingsMenu",
            "StartWithSanity",
        ]
        .iter()
        .any(|node| has_node(state, node))
    {
        result.status = BusinessStatus::Failed;
        result.reason = "startup_home_not_verified".into();
    }
    if result.status == BusinessStatus::Succeeded
        && state.registration.core_type == "StartUp"
        && let (Some(start), Some(end)) = (&state.login_started, &state.login_completed)
        && start.observed_at_ms > 0
        && start.observed_at_ms <= end.observed_at_ms
    {
        ledger.push(LedgerEvent::LoginSucceeded {
            business_id: state.registration.business_id.clone(),
            started_at_ms: start.observed_at_ms,
            observed_at_ms: end.observed_at_ms,
            evidence: vec![start.clone(), end.clone()],
        });
    }
    (result, ledger)
}
