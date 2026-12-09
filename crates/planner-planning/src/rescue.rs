//! Planning an on-demand rescue is impossible before live NoProxy/map evidence.
use crate::{
    Result,
    annihilation::RotationCandidate,
    array,
    copilot::{self, Budget, CopilotSnapshot, Script, resolve_formation},
    graph_assets, invalid,
    private_graph::{self, Nodes},
    text,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RescueContext {
    pub candidate: RotationCandidate,
    pub catalog_commit: String,
    pub prepared_at: i64,
    pub owned_operators: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_roster: Option<copilot::OperatorRoster>,
}
impl RescueContext {
    pub fn validate(&self) -> Result<()> {
        if self.catalog_commit.len() != 40
            || !self
                .catalog_commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || self.owned_operators.len() > 2000
            || self.owned_operators.iter().any(|n| n.is_empty())
            || self.candidate.name.is_empty()
            || self.candidate.available_from >= self.candidate.available_until
            || !self
                .candidate
                .stage_id
                .strip_prefix("camp_r_")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(invalid("invalid frozen annihilation rescue context"));
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NoProxyEvidence {
    pub requested_stage: String,
    pub game_stage_id: String,
    pub recognized_name: String,
    pub no_proxy: bool,
    pub observed_at: i64,
    pub references: Vec<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RescuePlan {
    pub game_stage_id: String,
    pub script_id: u64,
    pub filename: String,
    pub script_sha256: String,
    pub document: Value,
    pub copilot_params: Value,
    pub verify_nodes: Vec<String>,
    pub rejected: Vec<(u64, String)>,
    pub required_evidence: Vec<String>,
}
pub fn rescue_nodes(context: &RescueContext) -> Result<Nodes> {
    context.validate()?;
    let namespace = "Planner@Rescue";
    Ok(private_graph::prefix(
        graph_assets::nodes("rescue", namespace, json!({"stage":context.candidate.name})),
        namespace,
    ))
}
pub fn validate_live_map(context: &RescueContext, proof: &NoProxyEvidence, now: i64) -> Result<()> {
    context.validate()?;
    let c = &context.candidate;
    if proof.requested_stage != "Annihilation"
        || !proof.no_proxy
        || proof.game_stage_id != c.stage_id
        || proof.recognized_name != c.name
        || proof.references.is_empty()
        || proof.references.iter().any(|r| r.is_empty())
        || proof.observed_at < context.prepared_at
        || proof.observed_at > now
        || !(c.available_from..c.available_until).contains(&now)
    {
        return Err(invalid(
            "rescue search requires current live NoProxy and unique rotation/map evidence",
        ));
    }
    Ok(())
}
pub fn search_scripts(
    source: &CopilotSnapshot,
    context: &RescueContext,
    proof: &NoProxyEvidence,
    now: i64,
) -> Result<Vec<Script>> {
    validate_live_map(context, proof, now)?;
    let c = &context.candidate;
    let mut budget = Budget::default();
    let mut seen = BTreeSet::new();
    let mut scripts = vec![];
    for page in source.annihilation_pages.iter().take(20) {
        budget.consume(page)?;
        let rows = array(page, "data")?;
        let more = page
            .get("has_next")
            .and_then(Value::as_bool)
            .ok_or_else(|| invalid("annihilation pagination flag"))?;
        if more && rows.is_empty() {
            return Err(invalid("empty continuing annihilation page"));
        }
        for row in rows {
            let id = row
                .get("id")
                .and_then(Value::as_u64)
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid("annihilation script ID"))?;
            let author = row
                .get("uploader_id")
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_owned)
                        .or_else(|| v.as_u64().map(|n| n.to_string()))
                })
                .ok_or_else(|| invalid("annihilation uploader"))?;
            if !seen.insert(id) || author != copilot::CREATOR_ID {
                return Err(invalid(
                    "annihilation author or duplicate pagination identity",
                ));
            }
            let preview: Value = serde_json::from_str(&text(row, "content")?)
                .map_err(|_| invalid("annihilation preview JSON"))?;
            if preview["stage_name"].as_str() != Some(&c.stage_id)
                || row.get("available") != Some(&Value::Bool(true))
            {
                continue;
            }
            if scripts.len() >= copilot::MAX_SCRIPTS {
                return Err(invalid("annihilation candidate budget exceeded"));
            }
            let script = source.script(id, &mut budget)?;
            if script.document["stage_name"].as_str() != Some(&c.stage_id) {
                return Err(invalid("annihilation script body stage mismatch"));
            }
            scripts.push(script);
        }
        if !more {
            return Ok(scripts);
        }
    }
    Err(invalid(
        "annihilation search pagination incomplete or exceeds 20 pages",
    ))
}
pub fn prepare_rescue(
    source: &CopilotSnapshot,
    context: &RescueContext,
    proof: &NoProxyEvidence,
    now: i64,
) -> Result<RescuePlan> {
    let scripts = search_scripts(source, context, proof, now)?;
    plan_for_scripts(context, scripts)
}
pub fn plan_for_scripts(context: &RescueContext, scripts: Vec<Script>) -> Result<RescuePlan> {
    let mut rejected = vec![];
    for script in scripts {
        script.validate()?;
        if script.document["stage_name"].as_str() != Some(&context.candidate.stage_id) {
            return Err(invalid("annihilation script body stage mismatch"));
        }
        let eligible: &dyn copilot::OperatorEligibility = context
            .operator_roster
            .as_ref()
            .map(|roster| roster as &dyn copilot::OperatorEligibility)
            .unwrap_or(&context.owned_operators);
        match resolve_formation(&script.document, eligible, 0) {
            Ok(fixed) => {
                let bytes =
                    serde_json::to_vec(&fixed.document).map_err(|_| invalid("rescue JSON"))?;
                use sha2::{Digest, Sha256};
                let filename = "annihilation-rescue.json";
                return Ok(RescuePlan {
                    game_stage_id: context.candidate.stage_id.clone(),
                    script_id: script.id,
                    filename: filename.into(),
                    script_sha256: hex::encode(Sha256::digest(bytes)),
                    document: fixed.document,
                    copilot_params: planner_core::maa_task::Task::annihilation_rescue(&format!(
                        "@file:{filename}"
                    ))
                    .params,
                    verify_nodes: vec![
                        "Planner@Rescue@Wait".into(),
                        "Planner@Rescue@Stage0".into(),
                    ],
                    rejected,
                    required_evidence: vec![
                        "settlement recognition followed by delegation-ready recognition".into(),
                        "same unique current rotation map after the battle".into(),
                        "rotation remains open at verification".into(),
                    ],
                });
            }
            Err(error) => rejected.push((script.id, error.to_string())),
        }
    }
    Err(invalid(format!(
        "no usable owned-only annihilation copilot; rejected {} candidates",
        rejected.len()
    )))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RescueVerification {
    pub settlement_reference: Option<String>,
    pub delegation_ready_reference: Option<String>,
    pub delegation_after_settlement: bool,
    pub map_stage_ids: Vec<String>,
    pub observed_at: i64,
    pub copilot_chain_completed: bool,
    pub verification_chain_completed: bool,
}
/// Chain completion is a necessary transport signal; three positive game
/// observations are also required before certifying rescue as verified.
pub fn verify_rescue(context: &RescueContext, proof: &RescueVerification) -> Result<bool> {
    context.validate()?;
    Ok(proof.copilot_chain_completed
        && proof.verification_chain_completed
        && proof
            .settlement_reference
            .as_ref()
            .is_some_and(|r| !r.is_empty())
        && proof
            .delegation_ready_reference
            .as_ref()
            .is_some_and(|r| !r.is_empty())
        && proof.delegation_after_settlement
        && proof.map_stage_ids == [context.candidate.stage_id.clone()]
        && proof.observed_at >= context.prepared_at
        && (context.candidate.available_from..context.candidate.available_until)
            .contains(&proof.observed_at))
}
pub fn prepare_context(
    catalog: &crate::catalog::GameCatalog,
    campaign: &Value,
    cultivate: &Value,
    player: &Value,
    now: i64,
) -> Result<RescueContext> {
    let candidates = crate::annihilation::current_candidates(&catalog.stage_table, campaign, now)?;
    let context = RescueContext {
        candidate: candidates[0].clone(),
        catalog_commit: catalog.commit.clone(),
        prepared_at: now,
        owned_operators: crate::copilot::observe_operators(cultivate, player)?,
        operator_roster: Some(copilot::observe_operator_roster(cultivate, player)?),
    };
    context.validate()?;
    Ok(context)
}
