//! Worker request carries admitted immutable data, never credentials.
use crate::{Result, invalid, resources::MaterializedPlan};
use planner_runtime::core::{RunSpec, is_event_shop_entry};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorRequest {
    pub spec: RunSpec,
    pub prepared: MaterializedPlan,
    #[serde(default)]
    pub dynamic: DynamicContext,
}
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DynamicContext {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub commerce_resume: BTreeMap<String, CommerceResume>,
    /// Public creator-page/body snapshot; only searched after current live NoProxy proof.
    pub rescue_source: Option<RescueSource>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub rescue_on_demand: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommerceResume {
    pub primary: crate::BusinessResult,
    pub rewards: std::collections::BTreeSet<String>,
    pub fight_finished: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RescueSource {
    pub annihilation_pages: Vec<Value>,
    pub scripts: BTreeMap<u64, Value>,
}
impl RescueSource {
    pub fn snapshot(&self) -> Result<planner_planning::copilot::CopilotSnapshot> {
        if serde_json::to_vec(self)?.len() > planner_planning::copilot::MAX_TOTAL {
            return Err(invalid("rescue source byte budget"));
        }
        Ok(planner_planning::copilot::CopilotSnapshot {
            annihilation_pages: self.annihilation_pages.clone(),
            scripts: self.scripts.clone(),
            ..Default::default()
        })
    }
}
impl ExecutorRequest {
    pub fn new(
        spec: &RunSpec,
        prepared: MaterializedPlan,
        dynamic: DynamicContext,
    ) -> Result<Self> {
        let spec = prepared.apply_to(spec)?;
        Ok(Self {
            spec,
            prepared,
            dynamic,
        })
    }
    pub fn validate(&self) -> Result<()> {
        self.spec.validate()?;
        self.prepared.verify_files()?;
        let plan = &self.prepared.admitted.plan;
        if plan.processing_preparation_failed
            && plan.orundum.as_ref().is_some_and(|intent| {
                plan.diagnostics.iter().any(|diagnostic| {
                    diagnostic.kind == "processing"
                        && diagnostic.owners.contains(&intent.business_id)
                })
            })
        {
            return Err(invalid(
                "production intent owner has failed processing preparation",
            ));
        }
        if self.prepared.tasks.len() != plan.tasks.len()
            || self
                .prepared
                .tasks
                .iter()
                .zip(&plan.tasks)
                .any(|(ready, source)| {
                    ready.business_id != source.business_id
                        || ready.original_type != source.task_type
                })
        {
            return Err(invalid("materialized original task identity differs"));
        }
        if plan.processing.iter().any(|phase| {
            phase.before_task >= self.prepared.tasks.len()
                || self.prepared.tasks[phase.before_task].original_type != "Infrast"
        }) || plan
            .shops
            .iter()
            .any(|phase| phase.after_task >= self.prepared.tasks.len())
        {
            return Err(invalid("dynamic phase does not bind an admitted task"));
        }
        let clearance_index = plan.clearance.as_ref().and_then(|phase| phase.before_task);
        if plan.clearance.is_some()
            && clearance_index.is_none_or(|index| {
                plan.tasks
                    .get(index)
                    .is_none_or(|task| task.task_type != "Clearance")
            })
            || plan.tasks.iter().enumerate().any(|(index, task)| {
                task.task_type == "Clearance" && Some(index) != clearance_index
            })
        {
            return Err(invalid("activity clearance does not bind an explicit task"));
        }
        if plan.shop_medicine.iter().any(|(business, activity)| {
            !plan.shops.iter().any(|phase| {
                let task = &plan.tasks[phase.after_task];
                phase.plan.activity_id == *activity
                    && task.business_id == *business
                    && task.task_type == "Fight"
                    && task.annihilation_stage().is_none()
            })
        }) {
            return Err(invalid("shop medicine does not bind an activity Fight"));
        }
        if plan.farming_continuations.keys().any(|business| {
            plan.shop_medicine.contains_key(business)
                || !plan.tasks.iter().any(|task| {
                    task.business_id == *business
                        && task.task_type == "Fight"
                        && task.annihilation_stage().is_none()
                })
        }) {
            return Err(invalid("farming continuation has no matching Fight"));
        }
        if serde_json::to_value(&self.spec)?
            != serde_json::to_value(self.prepared.apply_to(&self.spec)?)?
        {
            return Err(invalid(
                "worker spec differs from materialized admitted plan",
            ));
        }
        for (index, task) in self.prepared.tasks.iter().enumerate() {
            if task.core.params.get("event_shop").is_some()
                || task.core.params.pointer("/params/event_shop").is_some()
                || is_event_shop_entry(&task.core.params)
            {
                return Err(invalid("direct event_shop task lacks a guarded ShopPhase"));
            }
            let goal = crate::runner::goal_for(&self.prepared, index)?;
            let mut validation = crate::evidence::Reducer::default();
            validation.register(crate::evidence::Registration {
                task_id: 1,
                business_id: task.business_id.clone(),
                core_type: task.core.name.clone(),
                goal,
            })?;
        }
        if let Some(source) = &self.dynamic.rescue_source {
            source.snapshot()?;
        }
        Ok(())
    }
}
