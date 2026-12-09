//! One live NoProxy-gated rescue, followed by settlement, delegation and map verification.
use crate::{
    EvidenceRef, Result,
    driver::{Driver, completed, has_node},
    evidence::{TaskGoal, TaskObservation},
    invalid,
    request::RescueSource,
};
use planner_planning::{
    daily::Attachment,
    rescue::{
        NoProxyEvidence, RescueContext, RescueVerification, prepare_rescue, rescue_nodes,
        verify_rescue,
    },
};
use planner_runtime::core::Task;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RescueReport {
    /// True once a Copilot battle has actually been submitted.
    pub attempted: bool,
    pub verified: bool,
    pub reason: String,
    pub script_id: Option<u64>,
    pub script_sha256: Option<String>,
    pub evidence: Vec<EvidenceRef>,
}
fn failure(reason: &str) -> RescueReport {
    RescueReport {
        attempted: false,
        verified: false,
        reason: reason.into(),
        script_id: None,
        script_sha256: None,
        evidence: vec![],
    }
}
fn reference(r: &EvidenceRef) -> String {
    format!("{}:{}", r.log, r.line)
}
pub fn execute(
    driver: &mut Driver<'_>,
    context: &RescueContext,
    requested_stage: &str,
    source: Option<&RescueSource>,
    trigger: &TaskObservation,
    business: &str,
) -> Result<RescueReport> {
    context.validate()?;
    if requested_stage != "Annihilation" {
        return Ok(failure("not_current_rotation"));
    }
    let trigger = driver.reducer.task(trigger.registration.task_id).filter(|current| {
        current.registration.business_id == business
            && current.registration.core_type == "Fight"
            && matches!(&current.registration.goal, TaskGoal::Annihilation { stage } if stage == "Annihilation")
    }).cloned().ok_or_else(|| invalid("rescue trigger is not from this live session"))?;
    if !completed(&trigger) {
        return Ok(failure("no_proxy_chain_unverified"));
    }
    let refs: Vec<_> = trigger
        .nodes
        .iter()
        .filter(|n| n.node.rsplit('@').next() == Some("UnableToAgent2"))
        .map(|n| n.reference.clone())
        .collect();
    if refs.is_empty() {
        return Ok(failure("current_no_proxy_evidence_missing"));
    }
    let now = driver.now()?;
    let no_proxy_at = refs
        .iter()
        .map(|r| i64::try_from(r.observed_at_ms / 1000).unwrap_or(i64::MAX))
        .max()
        .unwrap_or(i64::MIN);
    if no_proxy_at < context.prepared_at || no_proxy_at > now {
        return Ok(failure("no_proxy_evidence_outside_current_preparation"));
    }
    if !(context.candidate.available_from..context.candidate.available_until).contains(&now) {
        return Ok(failure("map_closed"));
    }
    if let Some(reason) = driver.missing_core_patch(&Task::new("Copilot", serde_json::json!({})))? {
        return Ok(failure(reason));
    }
    driver.install_phase(
        "rescue-navigation",
        &rescue_nodes(context)?,
        &BTreeMap::new(),
    )?;
    let identified = driver.step("Planner@Rescue", "Stage0", business)?;
    if !completed(&identified) || !has_node(&identified, "Stage0") {
        return Ok(failure("map_not_unique"));
    }
    let mut evidence = refs.clone();
    evidence.extend(identified.nodes.iter().map(|n| n.reference.clone()));
    let proof = NoProxyEvidence {
        requested_stage: requested_stage.into(),
        game_stage_id: context.candidate.stage_id.clone(),
        recognized_name: context.candidate.name.clone(),
        no_proxy: true,
        observed_at: no_proxy_at,
        references: evidence.iter().map(reference).collect(),
    };
    let plan = if let Some(source) = source {
        prepare_rescue(&source.snapshot()?, context, &proof, driver.now()?)
    } else {
        planner_planning::rescue::validate_live_map(context, &proof, driver.now()?)?;
        let Some(script) = driver.rescue_script(&context.candidate.stage_id)? else {
            return Ok(failure("confirmed_no_proxy_rescue_unavailable"));
        };
        planner_planning::rescue::plan_for_scripts(context, vec![script])
    };
    let plan = match plan {
        Ok(plan) => plan,
        Err(error) => return Ok(failure(&format!("rescue_candidate_unavailable: {error}"))),
    };
    let bytes = serde_json::to_vec(&plan.document)?;
    if crate::resources::hash(&bytes) != plan.script_sha256 {
        return Err(invalid("selected rescue body digest differs"));
    }
    let files = driver.install_phase(
        "rescue-script",
        &BTreeMap::new(),
        &BTreeMap::from([(
            plan.filename.clone(),
            Attachment::Json(plan.document.clone()),
        )]),
    )?;
    let params = crate::resources::rewrite_refs(&plan.copilot_params, &files)?;
    if !(context.candidate.available_from..context.candidate.available_until)
        .contains(&driver.now()?)
    {
        return Ok(failure("map_closed"));
    }
    let battle = driver.perform(Task::new("Copilot", params), business, TaskGoal::Ordinary)?;
    let mut report = RescueReport {
        attempted: true,
        verified: false,
        reason: "copilot_failed".into(),
        script_id: Some(plan.script_id),
        script_sha256: Some(plan.script_sha256),
        evidence,
    };
    if !completed(&battle) {
        return Ok(report);
    }
    let verify = driver.step("Planner@Rescue", "Wait", business)?;
    let mut settled = None;
    let mut ready = None;
    for node in &verify.nodes {
        match node.node.rsplit('@').next() {
            Some("Settled" | "SettledGeneric") => {
                settled = Some(node.reference.clone());
            }
            Some("Ready") if settled.is_some() => {
                ready = Some(node.reference.clone());
            }
            _ => {}
        }
    }
    if !completed(&verify) || settled.is_none() || ready.is_none() {
        report.reason = "settlement_or_delegation_unverified".into();
        return Ok(report);
    }
    report.evidence.extend(settled.clone());
    report.evidence.extend(ready.clone());
    let after = driver.step("Planner@Rescue", "Stage0", business)?;
    let proof = RescueVerification {
        settlement_reference: settled.as_ref().map(reference),
        delegation_ready_reference: ready.as_ref().map(reference),
        delegation_after_settlement: ready.is_some(),
        map_stage_ids: if completed(&after) && has_node(&after, "Stage0") {
            vec![context.candidate.stage_id.clone()]
        } else {
            vec![]
        },
        observed_at: driver.now()?,
        copilot_chain_completed: completed(&battle),
        verification_chain_completed: completed(&verify),
    };
    report.verified = verify_rescue(context, &proof)?;
    report.reason = if report.verified {
        "settlement_and_delegation_ready"
    } else {
        "post_battle_map_mismatch_or_closed"
    }
    .into();
    report
        .evidence
        .extend(after.nodes.iter().map(|n| n.reference.clone()));
    Ok(report)
}
