//! Account-specific weekly quota and activity recovery decisions.
use crate::{Result, invalid, shop::ShopPlan};
use serde::{Deserialize, Serialize};
use serde_json::Value;
pub fn game_day(now: i64) -> i64 {
    (now + 4 * 3600).div_euclid(86400) * 86400 - 4 * 3600
}
pub fn week_bounds(now: i64) -> (i64, i64) {
    let day = game_day(now);
    let weekday = (day + 4 * 3600)
        .div_euclid(86400)
        .checked_add(3)
        .unwrap()
        .rem_euclid(7);
    let start = day - weekday * 86400;
    (start, start + 7 * 86400)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeeklyProgress {
    pub current: u64,
    pub total: u64,
    pub observed_at: i64,
}
impl WeeklyProgress {
    pub fn complete(&self) -> bool {
        self.total > 0 && self.current == self.total
    }
}
pub fn observe_weekly_progress(player: &Value, now: i64) -> Option<WeeklyProgress> {
    let ts = player.get("status")?.get("storeTs")?.as_i64()?;
    let reward = player.get("campaign")?.get("reward")?;
    let current = reward.get("current")?.as_u64()?;
    let total = reward.get("total")?.as_u64()?;
    if !(week_bounds(now).0..=now).contains(&ts) || current > total || total == 0 {
        return None;
    }
    Some(WeeklyProgress {
        current,
        total,
        observed_at: ts,
    })
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnnihilationDecision {
    pub run: bool,
    pub week_start: i64,
    pub week_end: i64,
    pub reason: String,
    pub deferred_until: Option<i64>,
    pub completed: bool,
}
pub fn decide_annihilation(
    now: i64,
    shops: &[ShopPlan],
    progress: Option<&WeeklyProgress>,
) -> AnnihilationDecision {
    let (start, end) = week_bounds(now);
    let mut d = AnnihilationDecision {
        run: true,
        week_start: start,
        week_end: end,
        reason: if progress.is_some() {
            "周重置后尽早完成剿灭"
        } else {
            "本周进度未知，由 Core 在剿灭结算时确认周额度"
        }
        .into(),
        deferred_until: None,
        completed: false,
    };
    if progress.is_some_and(|p| start <= p.observed_at && p.observed_at <= now && p.complete()) {
        d.run = false;
        d.completed = true;
        d.reason = "本周剿灭额度已完成".into();
        return d;
    }
    if let Some(deadline) = shops
        .iter()
        .filter_map(|shop| shop.recovery_deadline(now))
        .filter(|deadline| end - deadline >= 86_400)
        .max()
    {
        d.run = false;
        d.reason = "活动处于补救时间，待关卡关闭后再刷剿灭".into();
        d.deferred_until = Some(deadline);
    }
    d
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RotationCandidate {
    pub stage_id: String,
    pub name: String,
    pub available_from: i64,
    pub available_until: i64,
}
pub fn current_candidates(
    stages: &Value,
    campaign: &Value,
    now: i64,
) -> Result<Vec<RotationCandidate>> {
    let mut available = std::collections::BTreeMap::new();
    for r in crate::array(campaign, "campaignRotateStageOpenTimes")? {
        let start = crate::number(r, "startTs")?;
        let end = crate::number(r, "endTs")?;
        if start <= now && now <= end {
            available.insert(
                crate::text(r, "stageId")?,
                (
                    start,
                    end.checked_add(1)
                        .ok_or_else(|| invalid("rotation end overflow"))?,
                ),
            );
        }
    }
    if available.len() != 1 {
        return Err(invalid("current annihilation rotation is not unique"));
    }
    let (id, (start, end)) = available.into_iter().next().unwrap();
    if !id
        .strip_prefix("camp_r_")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(invalid("annihilation candidate is not a rotating stage"));
    }
    let name = crate::text(&stages["stages"][&id], "name")?;
    if name.is_empty() {
        return Err(invalid("rotation name missing"));
    }
    Ok(vec![RotationCandidate {
        stage_id: id,
        name,
        available_from: start,
        available_until: end,
    }])
}
