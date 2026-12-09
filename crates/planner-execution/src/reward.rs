//! Reward execution retains the current-window gate and strips planner metadata from Core params.
use crate::{BusinessResult, BusinessStatus, Result, driver::Driver, evidence::TaskGoal, invalid};
use planner_planning::rewards::RewardMarker;
use planner_runtime::core::Task;
pub fn execute(
    driver: &mut Driver<'_>,
    mut task: Task,
    marker: &RewardMarker,
    business: &str,
) -> Result<BusinessResult> {
    marker.validate()?;
    driver.check()?;
    if !(marker.available_from..marker.available_until).contains(&driver.now()?) {
        return Ok(BusinessResult {
            id: business.into(),
            status: BusinessStatus::Skipped,
            reason: "activity_closed".into(),
            task_ids: vec![],
            evidence: vec![],
            details: serde_json::json!({}),
        });
    }
    if task.name != "Custom"
        || task.params["task_names"] != serde_json::json!([format!("{}@ToHome", marker.navigation)])
    {
        return Err(invalid("reward entry and marker differ"));
    }
    task.params
        .as_object_mut()
        .ok_or_else(|| invalid("reward params not object"))?
        .remove("activity_reward");
    let observation = driver.perform(
        task,
        business,
        TaskGoal::Reward {
            marker: marker.clone(),
        },
    )?;
    driver
        .reducer
        .result_for_task(observation.registration.task_id)
        .ok_or_else(|| invalid("reward outcome missing"))
}
