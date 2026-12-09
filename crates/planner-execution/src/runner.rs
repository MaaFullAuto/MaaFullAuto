//! Static worker-local execution. Dynamic daily stages are explicitly refused;
//! a later same-connection controller must execute them, not flatten them away.
use crate::{
    BusinessResult, BusinessStatus, ExecutionOutcome, ExecutionStatus, Result,
    evidence::{CopilotEntry, Reducer, Registration, TaskGoal, read_log},
    invalid,
    resources::{MaterializedPlan, PreparedTask},
};
use planner_planning::expert::ShardRecipe;
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    core::{self, CallbackSink, CoreApi, RunReport, RunSpec, Task, TransportOutcome},
    mumu::SessionProbe,
};
use serde_json::{Value, json};
use std::sync::Arc;
pub fn static_limitations(plan: &planner_planning::daily::DailyPlan) -> Vec<String> {
    let mut missing = vec![];
    if plan.orundum.is_some() {
        missing.push("production_intent_ack".into());
    }
    if plan
        .tasks
        .iter()
        .any(|t| t.params.contains_key("planner_shard_recipe"))
    {
        missing.push("native_infrast_recipe_submission".into());
    }
    if plan.clearance.is_some() {
        missing.push("same_connection_activity_clearance".into());
    }
    if !plan.processing.is_empty() {
        missing.push("dynamic_processing".into());
    }
    if !plan.shops.is_empty() {
        missing.push("guarded_shop_navigation_and_purchase".into());
    }
    if !plan.farming_continuations.is_empty() {
        missing.push("farming_drop_target_continuation".into());
    }
    if plan.annihilation_rescue.is_some() {
        missing.push("live_no_proxy_rescue".into());
    }
    if plan
        .tasks
        .iter()
        .any(|task| task.params.contains_key("activity_reward"))
    {
        missing.push("live_activity_reward_window_and_navigation".into());
    }
    if plan.tasks.iter().any(|task| {
        task.params.contains_key("event_shop")
            || task
                .params
                .get("task_names")
                .and_then(Value::as_array)
                .is_some_and(|names| names.iter().any(|name| name == "SS@Store@Begin"))
            || task
                .params
                .get("params")
                .is_some_and(|p| p.get("event_shop").is_some())
    }) {
        missing.push("live_event_shop_permission_and_eligibility".into());
    }
    missing
}
fn attachment_json<'a>(materialized: &'a MaterializedPlan, path: &str) -> Result<&'a Value> {
    let key = materialized
        .files
        .iter()
        .find(|(_, p)| p.to_str() == Some(path))
        .map(|(key, _)| key)
        .ok_or_else(|| invalid("Copilot file does not resolve to an admitted attachment"))?;
    match materialized
        .admitted
        .plan
        .attachments
        .get(key)
        .ok_or_else(|| invalid("resolved Copilot attachment is not admitted"))?
    {
        planner_planning::daily::Attachment::Json(v) => Ok(v),
        _ => Err(invalid("Copilot attachment is not JSON")),
    }
}
pub fn goal_for(materialized: &MaterializedPlan, index: usize) -> Result<TaskGoal> {
    let task = materialized
        .tasks
        .get(index)
        .ok_or_else(|| invalid("task index"))?;
    let original = materialized
        .admitted
        .plan
        .tasks
        .get(index)
        .ok_or_else(|| invalid("original task index missing"))?;
    let recipe = if let Some(marker) = task.core.params.get("planner_shard_recipe") {
        if task.core.name != "Infrast" {
            return Err(invalid("recipe marker requires Infrast"));
        }
        Some(serde_json::from_value::<ShardRecipe>(marker.clone())?)
    } else if task.core.name == "Infrast" {
        match materialized
            .admitted
            .plan
            .core
            .get("Infrast", "originium_shard_recipe")
            .or_else(|| task.core.params.get("originium_shard_recipe"))
        {
            None => None,
            Some(value) => match value.as_str() {
                Some("") => None,
                Some("Orirock") => Some(ShardRecipe::Orirock),
                Some("Device") => Some(ShardRecipe::Device),
                _ => return Err(invalid("invalid originium_shard_recipe")),
            },
        }
    } else {
        None
    };
    if let Some(intent) = materialized
        .admitted
        .plan
        .orundum
        .as_ref()
        .filter(|i| i.business_id == task.business_id)
    {
        if recipe != intent.recipe {
            return Err(invalid("production intent and explicit recipe differ"));
        }
        return Ok(TaskGoal::Production {
            intent: intent.clone(),
        });
    }
    if let Some(recipe) = recipe {
        return Ok(TaskGoal::InfrastRecipe { recipe });
    }
    if let Some(marker) = task.core.params.get("activity_reward") {
        let marker: planner_planning::rewards::RewardMarker =
            serde_json::from_value(marker.clone())?;
        marker.validate()?;
        if task.core.name != "Custom"
            || task.core.params["task_names"] != json!([format!("{}@ToHome", marker.navigation)])
        {
            return Err(invalid("activity reward task and marker entry differ"));
        }
        return Ok(TaskGoal::Reward { marker });
    }
    if let Some(stage) = original.annihilation_stage() {
        return Ok(TaskGoal::Annihilation {
            stage: stage.into(),
        });
    }
    if task.core.name == "Mall"
        && materialized
            .admitted
            .plan
            .core
            .get("Mall", "credit_fight")
            .unwrap_or(&task.core.params["credit_fight"])
            == true
    {
        return Ok(TaskGoal::CreditFight);
    }
    if task.core.name == "Fight" {
        return Ok(TaskGoal::Fight);
    }
    if task.core.name == "SSSCopilot"
        && materialized
            .admitted
            .plan
            .sss
            .iter()
            .any(|formation| formation.business_id == task.business_id)
    {
        return Ok(TaskGoal::Sss);
    }
    if task.core.name == "Copilot" {
        let mut entries = vec![];
        if let Some(list) = task.core.params.get("copilot_list") {
            for item in list
                .as_array()
                .ok_or_else(|| invalid("Copilot list must be an array"))?
            {
                let filename = item["filename"]
                    .as_str()
                    .ok_or_else(|| invalid("Copilot list filename"))?;
                let script = attachment_json(materialized, filename)?;
                let stage = script["stage_name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("Copilot stage identity"))?;
                entries.push(CopilotEntry {
                    entry_id: item["id"]
                        .as_i64()
                        .ok_or_else(|| invalid("Copilot list entry ID"))?,
                    filename: filename.into(),
                    script_stage_id: stage.into(),
                    game_stage_id: stage.into(),
                    code: item["nav_name_override"].as_str().unwrap_or("").into(),
                    is_raid: item["is_raid"].as_bool().unwrap_or(false),
                    script_id: 0,
                    activity_id: None,
                    ledger_stage_id: stage.into(),
                });
            }
        } else if let Some(filename) = task.core.params["filename"].as_str() {
            let script = attachment_json(materialized, filename)?;
            let stage = script["stage_name"]
                .as_str()
                .ok_or_else(|| invalid("single Copilot stage"))?;
            return Ok(TaskGoal::SingleCopilot {
                entry: Box::new(CopilotEntry {
                    entry_id: 0,
                    filename: filename.into(),
                    script_stage_id: stage.into(),
                    game_stage_id: stage.into(),
                    code: String::new(),
                    is_raid: false,
                    script_id: 0,
                    activity_id: None,
                    ledger_stage_id: stage.into(),
                }),
            });
        }
        return Ok(TaskGoal::Copilot { entries });
    }
    Ok(TaskGoal::Ordinary)
}
struct RecordingApi<'a> {
    inner: &'a mut dyn CoreApi,
    appended: Vec<i32>,
}
impl CoreApi for RecordingApi<'_> {
    fn version(&self) -> planner_runtime::Result<String> {
        self.inner.version()
    }
    fn prepare(&mut self, spec: &RunSpec, sink: Arc<CallbackSink>) -> planner_runtime::Result<()> {
        self.inner.prepare(spec, sink)
    }
    fn connect(&mut self, spec: &RunSpec) -> planner_runtime::Result<()> {
        self.inner.connect(spec)
    }
    fn accepts_task(&mut self, task: &Task) -> planner_runtime::Result<bool> {
        self.inner.accepts_task(task)
    }
    fn append(&mut self, task: &Task) -> planner_runtime::Result<i32> {
        let id = self.inner.append(task)?;
        self.appended.push(id);
        Ok(id)
    }
    fn start(&mut self) -> planner_runtime::Result<()> {
        self.inner.start()
    }
    fn running(&self) -> planner_runtime::Result<bool> {
        self.inner.running()
    }
    fn stop(&mut self) -> planner_runtime::Result<()> {
        self.inner.stop()
    }
}
/// Caller must own the worker process, instance occupancy and snapshot pins.
/// Never invoke this process-global Core adapter inside the daemon actor process.
pub fn execute_static(
    api: &mut dyn CoreApi,
    prepared: &MaterializedPlan,
    base: &RunSpec,
    sessions: &dyn SessionProbe,
    cancel: &Cancellation,
) -> Result<ExecutionOutcome> {
    let limitations = static_limitations(&prepared.admitted.plan);
    if !limitations.is_empty() {
        return Err(invalid(format!(
            "dynamic execution controller required: {}",
            limitations.join(", ")
        )));
    }
    let goals: Vec<_> = (0..prepared.tasks.len())
        .map(|index| goal_for(prepared, index))
        .collect::<Result<_>>()?;
    for (task, goal) in prepared.tasks.iter().zip(&goals) {
        let mut validation = Reducer::default();
        validation.register(Registration {
            task_id: 1,
            business_id: task.business_id.clone(),
            core_type: task.core.name.clone(),
            goal: goal.clone(),
        })?;
    }
    if prepared.tasks.is_empty() {
        return Ok(ExecutionOutcome {
            attempt_id: base.attempt_id.clone(),
            status: if prepared.admitted.plan.failures.is_empty() {
                ExecutionStatus::Finished
            } else {
                ExecutionStatus::Failed
            },
            businesses: prepared
                .admitted
                .plan
                .failures
                .iter()
                .map(|f| BusinessResult {
                    id: f.id.clone(),
                    status: BusinessStatus::Failed,
                    reason: f.reason.clone(),
                    task_ids: vec![],
                    evidence: vec![],
                    details: json!({"kind":f.kind}),
                })
                .collect(),
            ledger: vec![],
            callback_logs: vec![],
            interrupted_businesses: vec![],
            reason: None,
        });
    }
    let mut spec = prepared.apply_to(base)?;
    let mut submitted = Vec::new();
    let mut unsupported = Vec::new();
    for (index, task) in std::mem::take(&mut spec.tasks).into_iter().enumerate() {
        if let Some(reason) = spec.missing_core_patch(&task)? {
            unsupported.push(crate::engine::business(
                &prepared.tasks[index].business_id,
                BusinessStatus::Failed,
                reason,
            ));
        } else {
            submitted.push(index);
            spec.tasks.push(task);
        }
    }
    let mut recording = RecordingApi {
        inner: api,
        appended: vec![],
    };
    let result = if spec.tasks.is_empty() {
        Ok(RunReport {
            attempt_id: spec.attempt_id.clone(),
            outcome: TransportOutcome::ChainsCompleted,
            task_ids: vec![],
            callbacks: spec.callbacks.clone(),
            callback_count: 0,
            enhanced_screenshot: false,
        })
    } else {
        core::execute(&mut recording, &spec, sessions, cancel)
    };
    let ids = recording.appended.clone();
    let mut reducer = Reducer::new(spec.core_capabilities());
    for (&index, id) in submitted.iter().zip(&ids) {
        let task = &prepared.tasks[index];
        reducer.register(Registration {
            task_id: *id,
            business_id: task.business_id.clone(),
            core_type: task.core.name.clone(),
            goal: goals[index].clone(),
        })?;
    }
    let (mut status, mut reason) = transport_status(&result, ids.is_empty());
    let mut logs = vec![];
    if spec.callbacks.exists() {
        logs.push(spec.callbacks.to_string_lossy().into_owned());
        match read_log(&spec.callbacks, &mut reducer) {
            Ok(read) => {
                if read.partial_tail || read.invalid_line.is_some() {
                    status = ExecutionStatus::RecoveryRequired;
                    reason = Some(format!(
                        "callback journal incomplete: tail={}, line={:?}",
                        read.partial_tail, read.invalid_line
                    ));
                } else if let Ok(report) = &result
                    && report.callback_count != read.events
                {
                    status = ExecutionStatus::RecoveryRequired;
                    reason = Some("callback count differs from durable journal".into());
                }
            }
            Err(e) => {
                status = ExecutionStatus::RecoveryRequired;
                reason = Some(e.to_string());
            }
        }
    }
    if reducer.connection_failure.is_some() || reducer.disconnected.is_some() {
        status = ExecutionStatus::Disconnected;
        reason = Some("explicit Core connection/game disconnect evidence".into());
    }
    if let Err(e) = prepared.verify_files() {
        status = ExecutionStatus::RecoveryRequired;
        reason = Some(e.to_string());
    }
    let mut outcome = reducer.finish(&spec.attempt_id, status, reason, logs);
    outcome.businesses.extend(unsupported);
    for index in submitted.into_iter().skip(ids.len()) {
        let task = &prepared.tasks[index];
        outcome.businesses.push(BusinessResult {
            id: task.business_id.clone(),
            status: if cancel.is_cancelled() {
                BusinessStatus::Cancelled
            } else {
                BusinessStatus::Queued
            },
            reason: "not_appended_no_replay_performed".into(),
            task_ids: vec![],
            evidence: vec![],
            details: json!({}),
        });
    }
    for failure in &prepared.admitted.plan.failures {
        outcome.businesses.push(BusinessResult {
            id: failure.id.clone(),
            status: BusinessStatus::Failed,
            reason: failure.reason.clone(),
            task_ids: vec![],
            evidence: vec![],
            details: json!({"kind":failure.kind}),
        });
    }
    if outcome.status == ExecutionStatus::Finished
        && outcome
            .businesses
            .iter()
            .any(|b| matches!(b.status, BusinessStatus::Unknown | BusinessStatus::Running))
    {
        outcome.status = ExecutionStatus::RecoveryRequired;
        outcome.reason = Some("task finished transport without required business evidence".into());
    }
    if outcome.status == ExecutionStatus::Finished
        && outcome
            .businesses
            .iter()
            .any(|b| b.status == BusinessStatus::Failed)
    {
        outcome.status = ExecutionStatus::Failed;
    }
    if matches!(
        outcome.status,
        ExecutionStatus::RecoveryRequired
            | ExecutionStatus::Disconnected
            | ExecutionStatus::TimedOut
            | ExecutionStatus::Cancelled
    ) {
        for business in &outcome.businesses {
            if business.status == BusinessStatus::Unknown
                && !outcome.interrupted_businesses.contains(&business.id)
            {
                outcome.interrupted_businesses.push(business.id.clone());
            }
        }
    }
    Ok(outcome)
}
fn transport_status(
    result: &planner_runtime::Result<RunReport>,
    no_tasks: bool,
) -> (ExecutionStatus, Option<String>) {
    match result {
        Ok(report) => (
            match report.outcome {
                TransportOutcome::ChainsCompleted => ExecutionStatus::Finished,
                TransportOutcome::CoreError => ExecutionStatus::Failed,
                TransportOutcome::Cancelled => ExecutionStatus::Cancelled,
                TransportOutcome::TimedOut => ExecutionStatus::TimedOut,
            },
            None,
        ),
        Err(planner_runtime::Error::Cancelled) => (ExecutionStatus::Cancelled, None),
        Err(error) => (
            if no_tasks {
                ExecutionStatus::Failed
            } else {
                ExecutionStatus::RecoveryRequired
            },
            Some(error.to_string()),
        ),
    }
}
/// Stable mapping for direct worker integrations that already obtain task IDs.
pub fn register_tasks(
    reducer: &mut Reducer,
    tasks: &[PreparedTask],
    task_ids: &[i32],
    goals: &[TaskGoal],
) -> Result<()> {
    if task_ids.len() > tasks.len() || goals.len() != tasks.len() {
        return Err(invalid("task/goal/returned-ID mapping length differs"));
    }
    for (index, id) in task_ids.iter().enumerate() {
        reducer.register(Registration {
            task_id: *id,
            business_id: tasks[index].business_id.clone(),
            core_type: tasks[index].core.name.clone(),
            goal: goals[index].clone(),
        })?;
    }
    Ok(())
}
