use super::*;
pub fn business_report(
    outcome: planner_execution::ExecutionOutcome,
    manifest: &[planner_planning::daily::AdmittedBusiness],
    preparation_evidence: &str,
) -> Result<crate::daily::BusinessReport> {
    use crate::daily::{AppliedProduction, Business, BusinessReport, BusinessState};
    use planner_execution::{BusinessStatus, ExecutionStatus, LedgerEvent};
    let ids: BTreeSet<_> = manifest.iter().map(|node| node.id.as_str()).collect();
    if ids.len() != manifest.len()
        || outcome
            .businesses
            .iter()
            .any(|business| !ids.contains(business.id.as_str()))
    {
        return Err("execution report contains an unadmitted business identity".into());
    }
    let mut tasks = vec![];
    let mut unknown = false;
    for node in manifest {
        let result = outcome
            .businesses
            .iter()
            .find(|business| business.id == node.id);
        let (mut status, mut reason, mut evidence) = match result {
            Some(value) => (
                match value.status {
                    BusinessStatus::Succeeded => BusinessState::Completed,
                    BusinessStatus::Skipped => BusinessState::Skipped,
                    BusinessStatus::Failed => BusinessState::Failed,
                    BusinessStatus::Unknown | BusinessStatus::Running => BusinessState::Unknown,
                    BusinessStatus::Queued | BusinessStatus::Cancelled => BusinessState::Pending,
                },
                Some(value.reason.clone()),
                value.evidence.iter().map(evidence_ref).collect::<Vec<_>>(),
            ),
            None => match &node.state {
                planner_planning::daily::PreparedState::Skipped { reason } => (
                    BusinessState::Skipped,
                    Some(reason.clone()),
                    vec![preparation_evidence.into()],
                ),
                planner_planning::daily::PreparedState::Failed { reason } => (
                    BusinessState::Failed,
                    Some(reason.clone()),
                    vec![preparation_evidence.into()],
                ),
                planner_planning::daily::PreparedState::Ready => (
                    BusinessState::Unknown,
                    Some("admitted business has no execution evidence".into()),
                    vec![],
                ),
            },
        };
        let core_patch_required = status == BusinessState::Failed
            && reason
                .as_deref()
                .is_some_and(planner_runtime::core::CoreCapabilities::is_requirement_failure);
        if core_patch_required && evidence.is_empty() && !preparation_evidence.is_empty() {
            evidence.push(preparation_evidence.into());
        }
        if matches!(status, BusinessState::Completed | BusinessState::Failed)
            && evidence.is_empty()
            && !core_patch_required
        {
            if matches!(
                node.state,
                planner_planning::daily::PreparedState::Failed { .. }
            ) && !preparation_evidence.is_empty()
            {
                evidence.push(preparation_evidence.into());
            } else {
                status = BusinessState::Unknown;
                reason = Some("terminal business state lacks evidence".into());
            }
        }
        if matches!(
            node.state,
            planner_planning::daily::PreparedState::Failed { .. }
        ) && !preparation_evidence.is_empty()
            && !evidence.iter().any(|value| value == preparation_evidence)
        {
            evidence.push(preparation_evidence.into());
        }
        let retryable = status == BusinessState::Failed
            && !core_patch_required
            && matches!(
                outcome.status,
                ExecutionStatus::Finished | ExecutionStatus::Failed | ExecutionStatus::Yielded
            );
        unknown |= status == BusinessState::Unknown;
        tasks.push(Business {
            id: node.id.clone(),
            status,
            evidence,
            retryable,
            reason,
        });
    }
    let mut orundum = None;
    for event in &outcome.ledger {
        if let LedgerEvent::ProductionApplied {
            intent_id,
            business_id,
            evidence,
            ..
        } = event
        {
            if orundum.is_some() {
                return Err("multiple production intent applications in one attempt".into());
            }
            let at = evidence
                .iter()
                .map(|value| value.observed_at_ms / 1000)
                .max()
                .ok_or("production proof has no observation time")?;
            orundum = Some(AppliedProduction {
                intent_id: intent_id.clone(),
                business_id: business_id.clone(),
                attempt_id: outcome.attempt_id.clone(),
                applied_at: i64::try_from(at)
                    .map_err(|_| "production observation time outside range")?,
                mode: "orundum".into(),
                evidence: evidence.iter().map(evidence_ref).collect(),
            });
        }
    }
    Ok(BusinessReport {
        tasks,
        cancelled: outcome.status == ExecutionStatus::Cancelled,
        recovery_required: outcome.status != ExecutionStatus::Disconnected
            && (unknown
                || matches!(
                    outcome.status,
                    ExecutionStatus::RecoveryRequired | ExecutionStatus::TimedOut
                )),
        orundum,
        outcome: Some(outcome),
    })
}
fn evidence_ref(value: &planner_execution::EvidenceRef) -> String {
    format!("{}:{}", value.log, value.line)
}
