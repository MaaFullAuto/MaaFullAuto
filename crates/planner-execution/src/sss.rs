//! Official SSS preparation. The native SSSCopilot handles the battles.
use crate::{
    BusinessResult, BusinessStatus, EvidenceRef, LedgerEvent, Result,
    driver::{Driver, completed, has_node},
    evidence::TaskGoal,
    invalid, png,
};
use image::RgbImage;
use planner_planning::sss::Formation;
use planner_runtime::core::Task;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

fn screen(driver: &Driver<'_>) -> Result<RgbImage> {
    let image = png::decode(&driver.image_png()?)?;
    if u64::from(image.width()) * 9 != u64::from(image.height()) * 16 {
        return Err(invalid("保全编队需要 16:9 游戏画面"));
    }
    let rgb = image.to_rgb8();
    Ok(if rgb.dimensions() == (1280, 720) {
        rgb
    } else {
        image::imageops::resize(&rgb, 1280, 720, image::imageops::FilterType::Triangle)
    })
}

fn cyan([red, green, blue]: [u8; 3]) -> bool {
    blue > 130 && green > 105 && blue.saturating_sub(red) > 95
}

fn is_prts_cyan([red, green, blue]: [u8; 3]) -> bool {
    blue > 140 && green > 110 && blue.saturating_sub(red) > 50
}

fn is_orange([red, green, blue]: [u8; 3]) -> bool {
    red > 190 && (70..150).contains(&green) && blue < 60
}

fn is_red([red, green, blue]: [u8; 3]) -> bool {
    red > 170 && green < 65 && blue < 65
}

/// Verified on live 1280x720 screenshots (0/6, 4/6, 6/6 Standard & 6/6 Emergency):
/// `全权委托` can unlock before 6/6 (e.g. at 4/6), whereas full clearance of the current
/// big-cycle mode puts the `BEST RECORD` tag on floor 6 at x=930..1045, y=480..515
/// (Standard: ~366 orange px vs 0 at 0/6 & 4/6; Emergency: ~715 red px vs 0).
fn is_mode_full_cleared(image: &RgbImage, emergency: bool) -> bool {
    let count = (480..515u32)
        .flat_map(|y| (930..1045u32).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let px = image.get_pixel(x, y).0;
            if emergency { is_red(px) } else { is_orange(px) }
        })
        .count();
    if emergency {
        count >= 200
    } else {
        count >= 150
    }
}

/// Verified on live 1280x720 screenshots: unlocked 全权委托 shows a bright cyan PRTS banner
/// at x=915..1000, y=568..604 (~700 cyan px vs ~0 px when locked).
fn is_proxy_unlocked(image: &RgbImage) -> bool {
    let count = (568..604u32)
        .flat_map(|y| (915..1000u32).map(move |x| (x, y)))
        .filter(|&(x, y)| is_prts_cyan(image.get_pixel(x, y).0))
        .count();
    count >= 250
}

/// Verified on live 1280x720 screenshots: checked ☑ 全权委托 fills the checkbox interior
/// solid white (~144 px) and fills the button background bright cyan (~1523 px vs 0 px).
fn is_proxy_checked(image: &RgbImage) -> bool {
    let white_box = (579..591u32)
        .flat_map(|y| (1024..1036u32).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let [r, g, b] = image.get_pixel(x, y).0;
            r > 200 && g > 200 && b > 200
        })
        .count();
    let cyan_btn = (572..600u32)
        .flat_map(|y| (1045..1100u32).map(move |x| (x, y)))
        .filter(|&(x, y)| is_prts_cyan(image.get_pixel(x, y).0))
        .count();
    white_box >= 80 && cyan_btn >= 400
}

fn has_mission_claimable(image: &RgbImage) -> bool {
    let count = (148..174u32)
        .flat_map(|y| (970..1032u32).map(move |x| (x, y)))
        .filter(|&(x, y)| is_orange(image.get_pixel(x, y).0))
        .count();
    count >= 300
}

fn is_first_mission_card_orange(image: &RgbImage) -> bool {
    let count = (520..565u32)
        .flat_map(|y| (50..185u32).map(move |x| (x, y)))
        .filter(|&(x, y)| is_orange(image.get_pixel(x, y).0))
        .count();
    count >= 400
}

pub(crate) enum PrepareOutcome {
    NoTodo,
    ReadyForCopilot,
}

fn equipment_state(image: &RgbImage, index: usize) -> Result<bool> {
    let y = 154 + (index / 4) as u32 * 229;
    let base_x = 140 + (index % 4) as u32 * 315;
    let highlight = |x| {
        (y - 3..y + 4)
            .flat_map(|row| (x - 4..x + 5).map(move |col| (col, row)))
            .filter(|(col, row)| cyan(image.get_pixel(*col, *row).0))
            .count()
            > 30
    };
    match (highlight(base_x), highlight(base_x + 150)) {
        (true, false) => Ok(false),
        (false, true) => Ok(true),
        _ => Err(invalid(format!(
            "第 {} 项保全装备的 A/B 状态无法确认",
            index + 1
        ))),
    }
}

fn verified(driver: &mut Driver<'_>, plan: &Formation, start: &str, end: &str) -> Result<()> {
    let seen = driver.step(&plan.namespace, start, &plan.business_id)?;
    if completed(&seen) && has_node(&seen, end) {
        return Ok(());
    }
    Err(invalid(format!("保全编队未确认 {end}")))
}

/// Attaches the resolved 20-operator list onto a native `SSSCopilot` task so MaaCore's
/// patched `BattleFormationTask` selects all operators and skills natively.
pub(crate) fn attach_native_formation(task: &mut Task, plan: &Formation) {
    if plan.operators.is_empty() {
        return;
    }
    let opers: Vec<_> = plan
        .operators
        .iter()
        .map(|op| json!({"name": op.name, "skill": op.skill}))
        .collect();
    task.params["formation"] = json!(true);
    task.params["ignore_requirements"] = json!(true);
    task.params["formation_opers"] = json!(opers);
}

fn claim_missions_if_needed(driver: &mut Driver<'_>, plan: &Formation) -> Result<()> {
    let img = screen(driver)?;
    if !has_mission_claimable(&img) {
        return Ok(());
    }
    verified(driver, plan, "OpenMissions", "MissionPage")?;
    for _ in 0..8 {
        let card_img = screen(driver)?;
        if !is_first_mission_card_orange(&card_img) {
            break;
        }
        let res = driver.step(&plan.namespace, "ClaimFirstMission", &plan.business_id)?;
        if !completed(&res) {
            break;
        }
    }
    verified(driver, plan, "BackToSssHome", "SssHome")?;
    Ok(())
}

fn detected_mode(seen: &crate::evidence::TaskObservation) -> Option<bool> {
    if !completed(seen) {
        return None;
    }
    if has_node(seen, "ModeIsEmergency") || has_node(seen, "ModeIsEmergencyCond") {
        Some(true)
    } else if has_node(seen, "ModeIsStandard") {
        Some(false)
    } else {
        None
    }
}

fn ensure_mode(
    driver: &mut Driver<'_>,
    plan: &Formation,
    want_emergency: bool,
) -> Result<Vec<crate::EvidenceRef>> {
    let mut det = driver.step(&plan.namespace, "DetectMode", &plan.business_id)?;
    let is_emergency = detected_mode(&det).ok_or_else(|| invalid("无法识别当前保全补给模式"))?;
    if is_emergency != want_emergency {
        verified(driver, plan, "ToggleMode", "ToggleMode")?;
        det = driver.step(&plan.namespace, "DetectMode", &plan.business_id)?;
        let now_emergency =
            detected_mode(&det).ok_or_else(|| invalid("切换保全补给模式后状态无法确认"))?;
        if now_emergency != want_emergency {
            return Err(invalid(if want_emergency {
                "应急补给模式尚未解锁"
            } else {
                "无法切换回标准补给模式"
            }));
        }
    }
    Ok(det.evidence)
}

fn configure_equipment_to_team(driver: &mut Driver<'_>, plan: &Formation) -> Result<()> {
    let current = screen(driver)?;
    for (index, &wanted) in plan.equipment_b.iter().enumerate() {
        if equipment_state(&current, index)? != wanted {
            let step = format!("ToggleEquipment{index}");
            verified(driver, plan, &step, &step)?;
        }
    }
    verified(driver, plan, "Equipment", "Equipment")?;
    let current = screen(driver)?;
    for (index, &wanted) in plan.equipment_b.iter().enumerate() {
        if equipment_state(&current, index)? != wanted {
            return Err(invalid(format!("第 {} 项保全装备未成功切换", index + 1)));
        }
    }
    verified(driver, plan, "FinishEquipment", "Team")
}

fn ensure_sss_home(
    driver: &mut Driver<'_>,
    plan: &Formation,
    already_in_sss: &mut bool,
) -> Result<bool> {
    if *already_in_sss {
        let ret = driver.step(&plan.namespace, "ReturnToSssHome", &plan.business_id)?;
        if completed(&ret) && has_node(&ret, "SssHome") {
            return Ok(true);
        }
    }
    let nav = driver.step(&plan.namespace, "Navigate", &plan.business_id)?;
    if completed(&nav) && has_node(&nav, "TodoAvailable") {
        verified(driver, plan, "TodoToHome", "SssHome")?;
        *already_in_sss = true;
        return Ok(true);
    }
    if completed(&nav) && has_node(&nav, "NoTodo") {
        verified(driver, plan, "OpenRegularAffairs", "SssHome")?;
        *already_in_sss = true;
        return Ok(true);
    }
    Err(invalid("未确认终端保全入口"))
}

fn sss_result(
    business_id: &str,
    status: BusinessStatus,
    reason: impl Into<String>,
    evidence: Vec<EvidenceRef>,
) -> BusinessResult {
    BusinessResult {
        id: business_id.into(),
        status,
        evidence,
        reason: reason.into(),
        task_ids: vec![],
        details: json!({}),
    }
}

/// Executes an auto-SSS plan across all pending big-cycle slots (normal + emergency per map)
/// in a single session, backfilling already-6/6 slots into SQLite, claiming periodic missions,
/// and running small-cycle PRTS proxy (`全权委托`) ONLY when zero `SSSCopilot` battles ran.
pub(crate) fn execute_auto(
    driver: &mut Driver<'_>,
    formations: &[&Formation],
    base_core_task: &Task,
    files: &BTreeMap<String, PathBuf>,
    business_id: &str,
    extra_ledger: &mut Vec<LedgerEvent>,
) -> Result<BusinessResult> {
    let first = formations
        .first()
        .copied()
        .ok_or_else(|| invalid("自动保全计划为空"))?;
    let mut already_in_sss = false;
    if !ensure_sss_home(driver, first, &mut already_in_sss)? {
        return Ok(sss_result(
            business_id,
            BusinessStatus::Skipped,
            "终端待办没有保全派驻",
            vec![],
        ));
    }
    if first.claim_missions {
        let _ = claim_missions_if_needed(driver, first);
    }

    let slot_formations: Vec<&Formation> =
        formations.iter().copied().filter(|f| !f.proxy).collect();
    let proxy_formation = formations.iter().copied().find(|f| f.proxy);

    let mut any_copilot_run = false;
    let mut failed_towers: BTreeSet<String> = BTreeSet::new();
    let mut first_failure: Option<BusinessResult> = None;
    let mut collected_evidence: Vec<EvidenceRef> = Vec::new();
    let mut on_sss_home = true;

    for plan in slot_formations {
        if plan.emergency
            && plan
                .tower_id
                .as_deref()
                .is_some_and(|tid| failed_towers.contains(tid))
        {
            continue;
        }
        if !on_sss_home && !ensure_sss_home(driver, plan, &mut already_in_sss)? {
            return Ok(sss_result(
                business_id,
                BusinessStatus::Skipped,
                "终端待办没有保全派驻",
                collected_evidence,
            ));
        }
        verified(driver, plan, "OpenMap", "MapDetailReady")?;
        on_sss_home = false;
        let mode_evidence = ensure_mode(driver, plan, plan.emergency)?;
        let detail_img = screen(driver)?;

        if is_mode_full_cleared(&detail_img, plan.emergency) {
            if let (Some(season_id), Some(tower_id)) = (&plan.season_id, &plan.tower_id) {
                extra_ledger.push(LedgerEvent::SssSlotCleared {
                    season_id: season_id.clone(),
                    tower_id: tower_id.clone(),
                    emergency: plan.emergency,
                    evidence: mode_evidence.clone(),
                });
            }
            collected_evidence.extend(mode_evidence);
            continue;
        }

        if let Some(reason) = &plan.selection_error {
            if let Some(tid) = &plan.tower_id {
                failed_towers.insert(tid.clone());
            }
            first_failure = Some(sss_result(
                business_id,
                BusinessStatus::Unknown,
                format!("invalid execution input: {reason}"),
                collected_evidence.clone(),
            ));
            break;
        }

        any_copilot_run = true;
        verified(driver, plan, "Start", "Equipment")?;
        configure_equipment_to_team(driver, plan)?;

        let mut slot_task = base_core_task.clone();
        if let Some(file_ref) = &plan.filename {
            let resolved = if let Some(key) = file_ref.strip_prefix("@file:") {
                files
                    .get(key)
                    .ok_or_else(|| invalid("保全作业附件缺失"))?
                    .to_str()
                    .ok_or_else(|| invalid("保全作业路径编码无效"))?
            } else {
                file_ref.as_str()
            };
            slot_task.params["filename"] = json!(resolved);
        }
        attach_native_formation(&mut slot_task, plan);
        if let Some(missing) = driver.missing_core_patch(&slot_task)? {
            return Err(invalid(missing));
        }
        if !driver.accepts_task(&slot_task)? {
            return Err(invalid("Core 拒绝了保全作业"));
        }
        let observation = driver.perform(slot_task, business_id, TaskGoal::Sss)?;
        let slot_res = driver
            .reducer
            .result_for_task(observation.registration.task_id)
            .ok_or_else(|| invalid("保全任务结果缺失"))?;
        collected_evidence.extend(slot_res.evidence.clone());

        if slot_res.status == BusinessStatus::Succeeded && slot_res.reason == "sss_game_pass" {
            if let (Some(season_id), Some(tower_id)) = (&plan.season_id, &plan.tower_id) {
                extra_ledger.push(LedgerEvent::SssSlotCleared {
                    season_id: season_id.clone(),
                    tower_id: tower_id.clone(),
                    emergency: plan.emergency,
                    evidence: slot_res.evidence,
                });
            }
            if ensure_sss_home(driver, plan, &mut already_in_sss)? {
                on_sss_home = true;
                if plan.claim_missions {
                    let _ = claim_missions_if_needed(driver, plan);
                }
            } else {
                on_sss_home = false;
            }
        } else {
            if let Some(tid) = &plan.tower_id {
                failed_towers.insert(tid.clone());
            }
            first_failure = Some(slot_res);
            break;
        }
    }

    if let Some(fail) = first_failure {
        return Ok(fail);
    }

    // Never run PRTS proxy in the same session if any SSSCopilot battle was triggered.
    if any_copilot_run {
        return Ok(sss_result(
            business_id,
            BusinessStatus::Succeeded,
            "sss_game_pass",
            collected_evidence,
        ));
    }

    if let Some(proxy_plan) = proxy_formation {
        if !on_sss_home && !ensure_sss_home(driver, proxy_plan, &mut already_in_sss)? {
            return Ok(sss_result(
                business_id,
                BusinessStatus::Skipped,
                "终端待办没有保全派驻",
                collected_evidence,
            ));
        }
        verified(driver, proxy_plan, "OpenMap", "MapDetailReady")?;
        on_sss_home = false;
        let _ = ensure_mode(driver, proxy_plan, proxy_plan.emergency)?;
        let detail_img = screen(driver)?;
        if !is_proxy_unlocked(&detail_img) {
            return Ok(sss_result(
                business_id,
                BusinessStatus::Skipped,
                "当前保全地图尚未解锁全权委托",
                collected_evidence,
            ));
        }
        let target_runs = proxy_plan.proxy_runs.max(1);
        for run_idx in 0..target_runs {
            if run_idx > 0 && on_sss_home {
                verified(driver, proxy_plan, "OpenMap", "MapDetailReady")?;
                let _ = ensure_mode(driver, proxy_plan, proxy_plan.emergency)?;
            }
            let cur_img = screen(driver)?;
            if !is_proxy_checked(&cur_img) {
                verified(driver, proxy_plan, "ToggleProxy", "ToggleProxy")?;
                let checked_img = screen(driver)?;
                if !is_proxy_checked(&checked_img) {
                    return Err(invalid("全权委托勾选状态未确认"));
                }
            }
            let proxy_res = driver.step(&proxy_plan.namespace, "StartProxy", business_id)?;
            if has_node(&proxy_res, "ProxyInsufficient") {
                if !proxy_res.evidence.is_empty() {
                    extra_ledger.push(LedgerEvent::SssProxyShortage {
                        evidence: proxy_res.evidence.clone(),
                    });
                }
                let _ = ensure_sss_home(driver, proxy_plan, &mut already_in_sss);
                if run_idx > 0 {
                    if proxy_plan.claim_missions {
                        let _ = claim_missions_if_needed(driver, proxy_plan);
                    }
                    return Ok(sss_result(
                        business_id,
                        BusinessStatus::Succeeded,
                        "sss_proxy_completed",
                        collected_evidence,
                    ));
                }
                return Ok(sss_result(
                    business_id,
                    BusinessStatus::Skipped,
                    "全权代理卡不足，等待下次攒够后再自动代理",
                    collected_evidence,
                ));
            }
            if !completed(&proxy_res) {
                return Err(invalid("全权委托保全执行未确认完成"));
            }
            collected_evidence.extend(proxy_res.evidence.clone());
            on_sss_home =
                has_node(&proxy_res, "SssHome") && !has_node(&proxy_res, "MapDetailReady");
        }
        if ensure_sss_home(driver, proxy_plan, &mut already_in_sss).unwrap_or(false)
            && proxy_plan.claim_missions
        {
            let _ = claim_missions_if_needed(driver, proxy_plan);
        }
        return Ok(sss_result(
            business_id,
            BusinessStatus::Succeeded,
            "sss_proxy_completed",
            collected_evidence,
        ));
    }

    Ok(sss_result(
        business_id,
        BusinessStatus::Succeeded,
        "sss_slot_verified_cleared",
        collected_evidence,
    ))
}

pub(crate) fn prepare(driver: &mut Driver<'_>, plan: &Formation) -> Result<PrepareOutcome> {
    let nav = driver.step(&plan.namespace, "Navigate", &plan.business_id)?;
    if completed(&nav) && has_node(&nav, "NoTodo") {
        return Ok(PrepareOutcome::NoTodo);
    }
    if !completed(&nav) || !has_node(&nav, "TodoAvailable") {
        return Err(invalid("未确认终端保全待办"));
    }

    // Legacy manual SSS path (explicit local file without auto season tracking).
    if let Some(reason) = &plan.selection_error {
        return Err(invalid(reason));
    }
    verified(driver, plan, "Todo", "Equipment")?;
    configure_equipment_to_team(driver, plan)?;
    Ok(PrepareOutcome::ReadyForCopilot)
}
