//! Prepare an Official SSS run from its job data and the live Terminal UI.
use crate::{
    Result,
    copilot::{OperatorEligibility, OperatorRoster, resolve_formation},
    graph_assets, invalid,
    private_graph::{Nodes, prefix},
};
use planner_core::config::workspace::SssCandidate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSssTower {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSssSeason {
    pub season_id: String,
    pub start_ts: i64,
    pub end_ts: i64,
    pub towers: Vec<ActiveSssTower>,
}

/// Resolve the currently active SSS season and its 2 open maps from `climb_tower_table.json`.
pub fn active_season(climb_tower_table: &Value, now: i64) -> Option<ActiveSssSeason> {
    let seasons = climb_tower_table.get("seasonInfos")?.as_object()?;
    let tower_map = climb_tower_table.get("towers")?.as_object()?;
    let mut active: Vec<ActiveSssSeason> = seasons
        .iter()
        .filter_map(|(season_id, info)| {
            let start_ts = info.get("startTs")?.as_i64()?;
            let end_ts = info.get("endTs")?.as_i64()?;
            if !(start_ts <= now && now <= end_ts) {
                return None;
            }
            let towers = info
                .get("towers")?
                .as_array()?
                .iter()
                .filter_map(|tid| {
                    let id = tid.as_str()?.to_owned();
                    let name = tower_map.get(&id)?.get("name")?.as_str()?.trim().to_owned();
                    Some(ActiveSssTower { id, name })
                })
                .collect::<Vec<_>>();
            if towers.is_empty() {
                return None;
            }
            Some(ActiveSssSeason {
                season_id: season_id.clone(),
                start_ts,
                end_ts,
                towers,
            })
        })
        .collect();
    active.sort_by_key(|s| s.start_ts);
    active.pop()
}

/// Curated built-in 8-profession SSS tool_men candidate pool based on full-pool operator
/// progression statistics (ark.yituliu.cn/survey/operator-progression-statistics).
/// Follows SSS copilot constraints:
/// - Prefers popular, high-E2-rate, low/medium-cost operators across the full pool.
/// - Keeps infinite-duration (永续) skills (e.g. 煌 S2, 棘刺 S3, 白金 S2, 浊心斯卡蒂 S2,
///   纯烬艾雅法拉 S1, 乌尔比安 S2, 提丰 S2, 流明 S3), while excluding toggle/on-off skills
///   (e.g. 山 S2), enemy-required skills (e.g. 锏, 艾丽妮, 陈), weird attack ranges
///   (e.g. 黑 S3, 伊芙利特), and summon-cluttering branches (tactician, summoner, traper,
///   craftsman, 凛御银灰, 凯尔希, 维什戴尔, 巫恋).
/// - Vanguards strictly keep only ground pioneers (尖兵) that generate DP without
///   requiring enemies, excluding flagbearers (执旗手), agents (情报官), chargers (冲锋手),
///   tacticians (战术家), and counsellors (策士).
pub fn default_tool_men() -> BTreeMap<String, Vec<SssCandidate>> {
    let c = |name: &str, skill: u8| SssCandidate {
        name: name.to_owned(),
        skill,
    };
    BTreeMap::from([
        (
            "先锋".to_owned(),
            vec![
                c("德克萨斯", 2),
                c("推进之王", 1),
                c("嵯峨", 2),
                c("忍冬", 3),
                c("焰尾", 3),
                c("凛冬", 2),
                c("讯使", 2),
                c("清道夫", 2),
                c("青枳", 2),
                c("红隼", 2),
                c("贾维", 2),
                c("芬", 1),
                c("香草", 1),
            ],
        ),
        (
            "近卫".to_owned(),
            vec![
                c("塔露拉", 3),
                c("赤刃明霄陈", 3),
                c("拉普兰德", 2),
                c("乌尔比安", 2),
                c("玛恩纳", 3),
                c("棘刺", 3),
                c("煌", 2),
                c("怒潮凛冬", 2),
                c("司霆惊蛰", 2),
                c("山", 3),
                c("史尔特尔", 2),
                c("龙舌兰", 2),
                c("羽毛笔", 2),
                c("斯卡蒂", 3),
                c("幽灵鲨", 2),
                c("克莱门莎", 2),
                c("仇白", 3),
            ],
        ),
        (
            "重装".to_owned(),
            vec![
                c("塞雷娅", 1),
                c("黍", 1),
                c("古米", 1),
                c("瑕光", 1),
                c("临光", 1),
                c("机械师", 3),
                c("斩业星熊", 3),
                c("余", 2),
                c("星熊", 2),
                c("蛇屠箱", 2),
                c("号角", 3),
                c("年", 2),
                c("珊比", 3),
                c("涤火杰西卡", 2),
                c("角峰", 2),
                c("斑点", 1),
            ],
        ),
        (
            "狙击".to_owned(),
            vec![
                c("能天使", 3),
                c("娜仁图亚", 3),
                c("寒芒克洛丝", 2),
                c("空弦", 3),
                c("蓝毒", 1),
                c("灰烬", 2),
                c("梅", 2),
                c("白金", 2),
                c("流星", 1),
                c("杰西卡", 2),
                c("四月", 2),
                c("红云", 2),
                c("灰喉", 2),
                c("隐现", 2),
                c("安德切尔", 1),
                c("克洛丝", 1),
            ],
        ),
        (
            "术师".to_owned(),
            vec![
                c("阿米娅", 2),
                c("圣聆初雪", 2),
                c("逻各斯", 3),
                c("艾雅法拉", 3),
                c("荒芜拉普兰德", 3),
                c("澄闪", 3),
                c("刻俄柏", 2),
                c("莫菲丝", 3),
                c("林", 3),
                c("烛煌", 2),
                c("真言", 3),
                c("妮芙", 3),
                c("死芒", 2),
                c("卡达", 2),
                c("霍尔海雅", 3),
                c("卡涅利安", 3),
                c("史都华德", 1),
            ],
        ),
        (
            "医疗".to_owned(),
            vec![
                c("凯尔希·思衡托", 3),
                c("白面鸮", 2),
                c("焰影苇草", 3),
                c("流明", 3),
                c("夜莺", 3),
                c("华法琳", 1),
                c("纯烬艾雅法拉", 1),
                c("闪灵", 3),
                c("蜜莓", 1),
                c("调香师", 2),
                c("赫默", 2),
                c("苏苏洛", 2),
                c("清流", 2),
                c("絮雨", 2),
                c("桑葚", 1),
                c("乌啾", 1),
                c("褐果", 2),
            ],
        ),
        (
            "辅助".to_owned(),
            vec![
                c("遥", 2),
                c("冻河", 3),
                c("酒神", 2),
                c("铃兰", 3),
                c("浊心斯卡蒂", 2),
                c("塑心", 3),
                c("但书", 2),
                c("三角初华", 2),
                c("灵知", 3),
                c("魔王", 2),
                c("安洁莉娜", 3),
                c("淬羽赫默", 2),
                c("波登可", 2),
                c("初雪", 2),
                c("真理", 2),
                c("梓兰", 1),
            ],
        ),
        (
            "特种".to_owned(),
            vec![
                c("结城理", 3),
                c("予愿安洁莉娜", 2),
                c("歌蕾蒂娅", 1),
                c("麒麟R夜刀", 2),
                c("阿斯卡纶", 1),
                c("伊桑", 2),
                c("缄默德克萨斯", 3),
                c("温蒂", 2),
                c("砾", 2),
                c("若叶睦", 2),
                c("水月", 2),
                c("归溟幽灵鲨", 2),
                c("傀影", 2),
                c("红", 2),
                c("狮蝎", 1),
            ],
        ),
    ])
}

/// Merge user-configured `tool_men` overrides on top of `default_tool_men()`.
/// Any profession supplied by the user overrides that profession's candidate list;
/// unspecified professions inherit the curated built-in candidates.
pub fn merged_tool_men(
    overrides: Option<&BTreeMap<String, Vec<SssCandidate>>>,
) -> BTreeMap<String, Vec<SssCandidate>> {
    let mut merged = default_tool_men();
    if let Some(custom) = overrides {
        for (key, list) in custom {
            if let Some(canonical) = role(key) {
                merged.insert(canonical.to_owned(), list.clone());
            } else {
                merged.insert(key.clone(), list.clone());
            }
        }
    }
    merged
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Formation {
    pub business_id: String,
    pub namespace: String,
    pub operators: Vec<SssCandidate>,
    pub equipment_b: [bool; 8],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tower_id: Option<String>,
    #[serde(default)]
    pub emergency: bool,
    #[serde(default)]
    pub proxy: bool,
    #[serde(default)]
    pub proxy_runs: u8,
    #[serde(default)]
    pub claim_missions: bool,
}
pub fn equipment(job: &Value) -> Result<[bool; 8]> {
    let list = crate::array(job, "equipment")?;
    if list.len() != 8 {
        return Err(invalid("保全作业需要八项战术装备"));
    }
    let mut result = [false; 8];
    for (is_b, choice) in result.iter_mut().zip(list) {
        *is_b = match choice.as_str() {
            Some("A" | "a") => false,
            Some("B" | "b") => true,
            _ => return Err(invalid("保全战术装备须为 A 或 B")),
        };
    }
    Ok(result)
}

fn role(key: &str) -> Option<&'static str> {
    Some(match key.to_ascii_lowercase().as_str() {
        "pioneer" | "vanguard" | "先锋" => "先锋",
        "warrior" | "guard" | "近卫" => "近卫",
        "tank" | "defender" | "重装" => "重装",
        "sniper" | "狙击" => "狙击",
        "caster" | "术师" | "术士" => "术师",
        "medic" | "医疗" => "医疗",
        "support" | "supporter" | "辅助" => "辅助",
        "special" | "specialist" | "特种" => "特种",
        _ => return None,
    })
}

pub fn select_operators(
    job: &Value,
    candidates: &BTreeMap<String, Vec<SssCandidate>>,
    roster: &OperatorRoster,
) -> Result<(Value, Vec<SssCandidate>)> {
    let mut fixed = job.clone();
    if fixed.get("opers").is_none() && fixed.get("groups").is_none() {
        fixed["opers"] = json!([]);
    }
    let fixed = resolve_formation(&fixed, roster, 0)?.document;
    let mut selected = Vec::new();
    let mut used = BTreeSet::new();
    let named = fixed["opers"].as_array().into_iter().flatten().chain(
        fixed["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|g| &g["opers"][0]),
    );
    for operator in named {
        let name = crate::text(operator, "name")?;
        let skill = operator["skill"].as_u64().unwrap_or(0) as u8;
        if !used.insert(name.clone()) {
            return Err(invalid("保全指定干员重复"));
        }
        selected.push(SssCandidate { name, skill });
    }
    let mut pools = BTreeMap::new();
    let mut names = BTreeSet::new();
    for (key, list) in candidates {
        let role = role(key).ok_or_else(|| invalid(format!("未知保全工具人职业 {key}")))?;
        if pools.insert(role, list).is_some()
            || list.iter().any(|candidate| {
                candidate.name.is_empty()
                    || candidate.name.trim() != candidate.name
                    || candidate.name.chars().any(char::is_control)
                    || !(1..=3).contains(&candidate.skill)
                    || !names.insert(&candidate.name)
            })
        {
            return Err(invalid("保全工具人须使用唯一干员名和技能序号 1–3"));
        }
    }
    let mut seen = BTreeSet::new();
    for (key, count) in crate::object(&fixed["tool_men"])? {
        let role = role(key).ok_or_else(|| invalid(format!("未知保全作业职业 {key}")))?;
        let count = count
            .as_u64()
            .filter(|n| *n <= 20)
            .ok_or_else(|| invalid("保全工具人职业人数须为 0–20"))? as usize;
        if !seen.insert(role) {
            return Err(invalid(format!("保全作业重复定义 {role} 人数")));
        }
        let mut eligible: Vec<_> = pools
            .get(role)
            .into_iter()
            .flat_map(|list| list.iter())
            .filter(|c| {
                !used.contains(&c.name) && roster.can_use(&json!({"name":c.name,"skill":c.skill}))
            })
            .collect();
        eligible.sort_by_key(|c| {
            let training = &roster.0[&c.name];
            let mastery = training
                .mastery
                .get(usize::from(c.skill - 1))
                .copied()
                .flatten();
            Reverse((
                training.elite,
                training.level,
                training.skill_level,
                mastery,
            ))
        });
        if eligible.len() < count {
            return Err(invalid(format!(
                "保全{role}工具人需要 {count} 名，账号有 {} 名可用",
                eligible.len()
            )));
        }
        for operator in eligible.into_iter().take(count) {
            used.insert(operator.name.clone());
            selected.push(operator.clone());
        }
    }
    if selected.len() != 20 {
        return Err(invalid("保全阵容必须正好 20 名干员"));
    }
    Ok((fixed, selected))
}

/// Follows the Terminal's current-period To-Do entry. The selected map is
/// identified again on its detail page before opening a new commission.
pub fn navigation(job: &Value, namespace: &str) -> Result<Nodes> {
    let field = |key: &str| {
        job[key]
            .as_str()
            .filter(|text| !text.trim().is_empty() && !text.chars().any(char::is_control))
            .ok_or_else(|| invalid(format!("保全作业缺少 {key}")))
    };
    if job["type"] != "SSS" {
        return Err(invalid("保全作业需要 type = SSS"));
    }
    let stage = field("stage_name")?;
    let buff = field("buff")?;
    equipment(job)?;
    let strategy = match field("strategy")? {
        value @ ("优选策略" | "自由策略") => value,
        _ => return Err(invalid("保全作业的调配策略无效")),
    };
    Ok(prefix(
        graph_assets::nodes(
            "sss",
            namespace,
            json!({"stage":stage,"buff":buff,"strategy":strategy}),
        ),
        namespace,
    ))
}

/// Navigation graph for PRTS proxy (`全权委托`) runs where no copilot job JSON is needed.
pub fn proxy_navigation(stage: &str, namespace: &str) -> Result<Nodes> {
    let stage = stage.trim();
    if stage.is_empty() || stage.chars().any(char::is_control) {
        return Err(invalid("全权委托保全缺少有效地图名"));
    }
    Ok(prefix(
        graph_assets::nodes(
            "sss",
            namespace,
            json!({"stage": stage, "buff": "战地援护无人机", "strategy": "优选策略"}),
        ),
        namespace,
    ))
}
