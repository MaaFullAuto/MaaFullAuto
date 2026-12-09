use crate::{
    BusinessResult, BusinessStatus, Result,
    driver::{Driver, completed, has_node},
    evidence::{TaskGoal, TaskObservation},
    invalid,
};
use planner_core::config::CoreParameters;
use planner_planning::stronghold::NAMESPACE;
use planner_runtime::core::Task;
use serde_json::json;

pub(crate) fn execute(
    driver: &mut Driver<'_>,
    task: Task,
    core: &CoreParameters,
    business: &str,
) -> Result<BusinessResult> {
    let settings = |name| core.get(&task.name, name).or_else(|| task.params.get(name));
    let score = settings("mode").and_then(|value| value.as_str()) == Some("score");
    if !score && settings("theme").and_then(|value| value.as_str()) == Some("Alliance") {
        return Ok(result(
            business,
            BusinessStatus::Skipped,
            "当前未开放卫戍协议：盟约",
            None,
        ));
    }
    let nav = driver.step(NAMESPACE, "Navigate", business)?;
    if !completed(&nav) {
        return Ok(result(
            business,
            BusinessStatus::Unknown,
            "未确认卫戍协议入口",
            Some(&nav),
        ));
    }
    for (node, reason) in [
        ("Locked", "完成入门协议后才能启动个人模拟"),
        ("Tutorial", "完成入门协议后才能启动个人模拟"),
        ("Saved", "卫戍协议已有模拟存档，请先在游戏内处理"),
    ] {
        if has_node(&nav, node) {
            return Ok(result(
                business,
                BusinessStatus::Skipped,
                reason,
                Some(&nav),
            ));
        }
    }
    if !has_node(&nav, "Ready") {
        return Ok(result(
            business,
            BusinessStatus::Unknown,
            "未找到卫戍协议的极速模拟入口",
            Some(&nav),
        ));
    }
    let goal = if score {
        TaskGoal::Ordinary
    } else {
        let attempts = settings("attempts")
            .and_then(|value| value.as_u64())
            .unwrap_or(0);
        TaskGoal::StrongholdBadge { attempts }
    };
    if !driver.accepts_task(&task)? {
        return Ok(result(
            business,
            BusinessStatus::Failed,
            "Core 拒绝了卫戍协议任务或参数",
            Some(&nav),
        ));
    }
    let actual = driver.perform(task, business, goal)?;
    driver
        .reducer
        .result_for_task(actual.registration.task_id)
        .ok_or_else(|| invalid("卫戍协议任务没有可归属的回调"))
}

fn result(
    business: &str,
    status: BusinessStatus,
    reason: &str,
    nav: Option<&TaskObservation>,
) -> BusinessResult {
    BusinessResult {
        id: business.into(),
        status,
        reason: reason.into(),
        task_ids: nav.iter().map(|nav| nav.registration.task_id).collect(),
        evidence: nav
            .iter()
            .flat_map(|nav| nav.nodes.iter().map(|node| node.reference.clone()))
            .collect(),
        details: json!({}),
    }
}
