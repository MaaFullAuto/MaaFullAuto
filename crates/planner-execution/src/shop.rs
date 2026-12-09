//! Guarded live activity shop navigation and purchase.
use crate::{
    BusinessResult, BusinessStatus, EvidenceRef, LedgerEvent, Result,
    driver::{Driver, completed, has_node},
    evidence::TaskGoal,
};
use planner_planning::{
    catalog::StageKey,
    shop::{ShopEligibility, ShopOutcome, ShopPhase, ShopPlan, ShopProof, shop_eligibility},
};
use planner_runtime::core::Task;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
/// Structured callback evidence for one registered purchase task.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PurchaseObservation {
    receipt: Option<(serde_json::Value, EvidenceRef)>,
    completed: Option<EvidenceRef>,
    failure: Option<EvidenceRef>,
}
impl PurchaseObservation {
    pub(crate) fn consume(
        &mut self,
        message: i32,
        payload: &serde_json::Value,
        reference: &EvidenceRef,
    ) {
        let plugin = payload["subtask"] == "EventShopTask";
        if message == 10000 || message == 20000 && plugin {
            self.failure = Some(reference.clone());
        }
        if message == 10002 {
            self.completed.get_or_insert(reference.clone());
        }
        let structured = message == 20003 && payload["what"] == "EventShopResult";
        let details = &payload["details"];
        if structured || plugin && matches!(message, 20000 | 20002) {
            if details["reason"] == "failed" {
                self.failure = Some(reference.clone());
            }
            if details["reason"].is_string()
                && details["purchased_count"].as_u64().is_some()
                && (structured || self.receipt.is_none())
            {
                self.receipt = Some((details.clone(), reference.clone()));
            }
        }
    }
    pub(crate) fn summarize(
        &self,
        plan: &ShopPlan,
        chain_ok: bool,
        result: &mut BusinessResult,
    ) -> Option<LedgerEvent> {
        if let Some((details, reference)) = &self.receipt {
            result.details["event_shop_result"] = details.clone();
            result.evidence.push(reference.clone());
        }
        if let Some(reference) = &self.failure {
            result.evidence.push(reference.clone());
            result.status = BusinessStatus::Failed;
            result.reason = "event_shop_plugin_failed".into();
            return None;
        }
        if !chain_ok {
            return None;
        }
        let chain_end = self.completed.as_ref()?;
        let (details, reference) = self.receipt.as_ref()?;
        let reason = details["reason"].as_str()?;
        let complete = match reason {
            "completed" | "unlimited_reached" => true,
            "underfunded" => false,
            _ => return None,
        };
        let proof = ShopProof {
            activity_id: plan.activity_id.clone(),
            fingerprint: plan.fingerprint.clone(),
            started: true,
            chain_completed: true,
            completion_reference: complete.then(|| format!("{}:{}", reference.log, reference.line)),
            insufficient_currency_reference: (!complete)
                .then(|| format!("{}:{}", reference.log, reference.line)),
            observed_at: i64::try_from(chain_end.observed_at_ms / 1000).unwrap_or(i64::MAX),
        };
        result.details["shop_outcome"] = serde_json::json!(proof.outcome());
        match proof.outcome() {
            ShopOutcome::Completed
                if shop_eligibility(plan, &plan.completed, proof.observed_at)
                    == ShopEligibility::Ready =>
            {
                result.status = BusinessStatus::Succeeded;
                result.reason = "event_shop_purchase_verified".into();
                Some(LedgerEvent::ShopCompleted {
                    proof,
                    evidence: vec![reference.clone(), chain_end.clone()],
                })
            }
            ShopOutcome::InsufficientCurrency => {
                result.status = BusinessStatus::Skipped;
                result.reason = "insufficient_currency".into();
                None
            }
            _ => None,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShopReport {
    pub business: BusinessResult,
    pub activity_id: String,
    pub navigation_outcome: String,
    pub navigation_phase: Option<String>,
    pub navigation_evidence: Vec<EvidenceRef>,
}
fn result(
    business: &str,
    status: BusinessStatus,
    reason: &str,
    evidence: Vec<EvidenceRef>,
) -> BusinessResult {
    BusinessResult {
        id: business.into(),
        status,
        reason: reason.into(),
        task_ids: vec![],
        evidence,
        details: serde_json::json!({}),
    }
}
pub fn execute(
    driver: &mut Driver<'_>,
    phase: &ShopPhase,
    completed_stages: &BTreeSet<StageKey>,
    business: &str,
) -> Result<ShopReport> {
    execute_after_fight(driver, phase, completed_stages, business, true)
}
pub fn execute_after_fight(
    driver: &mut Driver<'_>,
    phase: &ShopPhase,
    completed_stages: &BTreeSet<StageKey>,
    business: &str,
    allow_navigation: bool,
) -> Result<ShopReport> {
    execute_from(
        driver,
        phase,
        completed_stages,
        business,
        allow_navigation,
        false,
    )
}
pub(crate) fn execute_from(
    driver: &mut Driver<'_>,
    phase: &ShopPhase,
    completed_stages: &BTreeSet<StageKey>,
    business: &str,
    allow_navigation: bool,
    from_missions: bool,
) -> Result<ShopReport> {
    let mut report = ShopReport {
        business: result(
            business,
            BusinessStatus::Unknown,
            "missing_shop_evidence",
            vec![],
        ),
        activity_id: phase.plan.activity_id.clone(),
        navigation_outcome: "not_attempted".into(),
        navigation_phase: None,
        navigation_evidence: vec![],
    };
    if phase.plan.garbage {
        report.business = result(
            business,
            BusinessStatus::Skipped,
            "already_completed",
            vec![],
        );
        return Ok(report);
    }
    if !driver.core_capabilities().structured_event_shop() {
        report.business = result(
            business,
            BusinessStatus::Failed,
            "core_patch_required:event_shop_result",
            vec![],
        );
        return Ok(report);
    }
    let eligibility = shop_eligibility(&phase.plan, completed_stages, driver.now()?);
    if eligibility != ShopEligibility::Ready {
        report.business = result(
            business,
            BusinessStatus::Skipped,
            &format!("{eligibility:?}"),
            vec![],
        );
        return Ok(report);
    }
    if !allow_navigation {
        report.business.reason = "primary_task_not_verified".into();
        return Ok(report);
    }
    if let Some(reason) = &phase.blocked_reason {
        report.business = result(business, BusinessStatus::Failed, reason, vec![]);
        return Ok(report);
    }
    let internal = business.to_owned();
    let entry = if from_missions {
        "FromActivity"
    } else {
        "Direct"
    };
    let mut on_shop = false;
    if driver.has_node_definition(&phase.navigation, entry) {
        let observation = driver.step(&phase.navigation, entry, &internal)?;
        on_shop = completed(&observation) && has_node(&observation, "ShopReady");
        if on_shop {
            report.navigation_phase = Some(entry.into());
            report.navigation_evidence.extend(observation.evidence);
            report
                .navigation_evidence
                .extend(observation.nodes.into_iter().map(|node| node.reference));
        }
    }
    for node in ["ToHome", "Terminal", "Open"]
        .into_iter()
        .filter(|_| !on_shop)
    {
        driver.check()?;
        if shop_eligibility(&phase.plan, completed_stages, driver.now()?) != ShopEligibility::Ready
        {
            report.business = result(business, BusinessStatus::Skipped, "activity_closed", vec![]);
            return Ok(report);
        }
        report.navigation_phase = Some(node.into());
        let observation = driver.step(&phase.navigation, node, &internal)?;
        report
            .navigation_evidence
            .extend(observation.evidence.clone());
        report
            .navigation_evidence
            .extend(observation.nodes.iter().map(|node| node.reference.clone()));
        if !completed(&observation) || (node == "Open" && !has_node(&observation, "ShopReady")) {
            report.navigation_outcome = "failed".into();
            report.business = result(
                business,
                BusinessStatus::Unknown,
                "navigation_unverified",
                observation.evidence,
            );
            return Ok(report);
        }
    }
    report.navigation_outcome = "succeeded".into();
    if shop_eligibility(&phase.plan, completed_stages, driver.now()?) != ShopEligibility::Ready {
        report.business = result(business, BusinessStatus::Skipped, "activity_closed", vec![]);
        return Ok(report);
    }
    let mut plan = phase.plan.clone();
    plan.completed = completed_stages.clone();
    let observation = driver.perform(
        Task {
            name: "Custom".into(),
            params: phase.purchase_params.clone(),
        },
        business,
        TaskGoal::Shop {
            plan: Box::new(plan),
        },
    )?;
    if driver.shop_yielded() {
        report.business = result(
            business,
            BusinessStatus::Queued,
            "infrast_audit_yield",
            observation.evidence,
        );
    } else if let Some(value) = driver
        .reducer
        .result_for_task(observation.registration.task_id)
    {
        report.business = value;
    }
    Ok(report)
}
