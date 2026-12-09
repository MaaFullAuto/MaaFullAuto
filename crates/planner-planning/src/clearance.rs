use crate::{
    Result,
    activity::{ActivityData, SideStory},
    catalog::{GameCatalog, StageKey, activity_scope, trailing_stories},
    copilot::{CopilotTarget, Script, stage_definitions, targets},
    graph_assets, invalid, object,
    private_graph::{self, Nodes},
    text,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Battle,
    RaidProbe,
    MissingTutorial,
    TailStory,
    ReopenProxy,
    ReopenRaid,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClearanceTarget {
    #[serde(flatten)]
    pub target: CopilotTarget,
    pub filename: Option<String>,
    pub script_stage_id: String,
    pub navigation: String,
    pub zone_id: String,
    pub kind: TargetKind,
    pub prerequisites: Vec<StageKey>,
    pub formation_group: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SelectionDecision {
    pub region: String,
    pub status: String,
    pub set_id: Option<u64>,
    pub name: Option<String>,
    pub missing_operators: BTreeMap<u64, Vec<String>>,
    pub missing_tutorials: Vec<String>,
    pub formation_reuse: bool,
    pub formation_reuse_reason: Option<String>,
    pub rejected: Vec<(u64, String)>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MissingCopilot {
    pub stage: StageKey,
    pub code: String,
    pub region: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClearancePlan {
    pub activity_id: String,
    pub activity_name: String,
    pub targets: Vec<ClearanceTarget>,
    pub completed: BTreeSet<StageKey>,
    pub required: Vec<StageKey>,
    pub catalog_complete: bool,
    pub catalog_commit: String,
    pub available_from: i64,
    pub available_until: i64,
    pub selection: Vec<SelectionDecision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_copilots: Vec<MissingCopilot>,
    pub before_task: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen_operators: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reopen_proxy_medicine: Option<ReopenProxyMedicine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_roster: Option<crate::copilot::OperatorRoster>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReopenProxyMedicine {
    pub limit: Option<u32>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PreparedClearance {
    pub plan: ClearancePlan,
    pub attachments: BTreeMap<String, Value>,
    pub resource_tasks: Nodes,
}

pub fn prepare_reopen(
    catalog: &GameCatalog,
    story: &SideStory,
    activity: &str,
    completed: &BTreeSet<StageKey>,
    owned: &BTreeSet<String>,
    now: i64,
) -> Result<PreparedClearance> {
    let open = crate::catalog::ss_reopen_scope(catalog, activity, Some(now))?;
    let mut resource_tasks = Nodes::new();
    let mut targets = Vec::new();
    let mut opened: Vec<_> = open
        .required
        .iter()
        .filter(|key| !completed.contains(*key))
        .collect();
    opened.sort_by_key(|(id, raid)| {
        let code = catalog.stages()[id]["code"].as_str().unwrap_or_default();
        let number = code
            .rsplit_once('-')
            .and_then(|(_, n)| n.parse::<u64>().ok());
        (*raid, number, id.as_str())
    });
    for (id, raid) in opened {
        let stage = &catalog.stages()[id];
        let code = text(stage, "code")?;
        let zone = text(stage, "zoneId")?;
        let region = text(&catalog.zone_table["zones"][&zone], "zoneNameSecond")?;
        let navigation = format!("Planner@Reopen{}", targets.len());
        let mut nodes = navigation_nodes(
            &navigation,
            &story.name,
            region.trim_matches(['“', '”', '"']),
            &zone_codes(catalog, &zone),
            &catalog.labels(activity)?,
        );
        if !raid {
            // Bind the target OCR in Core's prefixed stage-navigation graph.
            nodes.extend(private_graph::prefix(
                graph_assets::nodes("reopen", &navigation, json!({"code":code})),
                &navigation,
            ));
        }
        private_graph::merge(&mut resource_tasks, &nodes)?;
        targets.push(ClearanceTarget {
            target: CopilotTarget {
                script_id: 0,
                stage_id: id.clone(),
                code,
                is_raid: *raid,
                game_stage_id: if *raid {
                    text(stage, "hardStagedId")?
                } else {
                    id.clone()
                },
            },
            filename: None,
            script_stage_id: id.clone(),
            navigation,
            zone_id: zone,
            kind: if *raid {
                TargetKind::ReopenRaid
            } else {
                TargetKind::ReopenProxy
            },
            prerequisites: vec![],
            formation_group: None,
        });
    }
    Ok(PreparedClearance {
        plan: ClearancePlan {
            activity_id: activity.into(),
            activity_name: story.name.clone(),
            targets,
            completed: completed.clone(),
            required: open.required,
            catalog_complete: open.catalog_complete,
            catalog_commit: catalog.commit.clone(),
            available_from: story.window.starts_at,
            available_until: story.window.ends_at,
            selection: vec![],
            missing_copilots: vec![],
            before_task: None,
            reopen_operators: Some(owned.clone()),
            reopen_proxy_medicine: None,
            operator_roster: None,
        },
        attachments: BTreeMap::new(),
        resource_tasks,
    })
}
pub fn navigation_nodes(
    prefix: &str,
    activity: &str,
    region: &str,
    codes: &[String],
    labels: &[String],
) -> Nodes {
    let mut nodes = private_graph::home(prefix);
    nodes.extend(graph_assets::nodes("terminal", prefix, json!({})));
    nodes.extend(graph_assets::nodes(
        "clearance",
        prefix,
        json!({"region":region,"codes":codes}),
    ));
    nodes.extend(private_graph::entry(
        prefix,
        "Activity",
        activity,
        labels,
        vec![],
    ));
    nodes.extend(private_graph::page(
        prefix,
        "Map",
        &["Region".into()],
        "SwitchArea",
    ));
    private_graph::prefix(nodes, prefix)
}
fn matching_story<'a>(
    catalog: &GameCatalog,
    activity: &'a ActivityData,
    names: &BTreeSet<String>,
    now: i64,
) -> Result<(&'a SideStory, String)> {
    let active: Vec<_> = activity
        .active_side_stories(now)
        .filter(|s| names.contains(&s.name))
        .collect();
    if active.len() != 1 || names.len() != 1 {
        return Err(invalid(
            "scripts do not uniquely identify one active MAA activity",
        ));
    }
    let story = active[0];
    let candidates: Vec<_> = object(&catalog.activity_table["basicInfo"])?
        .values()
        .filter(|v| {
            v["name"].as_str() == Some(&story.name)
                && v["startTime"].as_i64().is_some_and(|t| t <= now)
                && v["endTime"].as_i64().is_some_and(|t| now <= t)
        })
        .collect();
    if candidates.len() != 1 {
        return Err(invalid("current activity ID is not unique"));
    }
    Ok((story, text(candidates[0], "id")?))
}
pub fn prepare_clearance(
    scripts: &[Script],
    catalog: &GameCatalog,
    activity: &ActivityData,
    now: i64,
    activity_id: Option<&str>,
) -> Result<PreparedClearance> {
    let stages = catalog.stages();
    let mapping = object(&catalog.activity_table["zoneToActivity"])?;
    let basic = &catalog.activity_table["basicInfo"];
    let mut names = BTreeSet::new();
    for script in scripts {
        script.validate()?;
        let id = text(&script.document, "stage_name")?;
        let stage = stages
            .get(&id)
            .ok_or_else(|| invalid("script stage absent from frozen catalog"))?;
        let zone = text(stage, "zoneId")?;
        let owner = mapping
            .get(&zone)
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("script activity mapping missing"))?;
        names.insert(text(&basic[owner], "name")?);
    }
    if let Some(id) = activity_id {
        names.insert(text(&basic[id], "name")?);
    }
    let (story, current_id) = matching_story(catalog, activity, &names, now)?;
    let mut rewritten = vec![];
    let mut originals = BTreeMap::new();
    for script in scripts {
        let id = text(&script.document, "stage_name")?;
        let original = &stages[&id];
        let source_code = text(original, "code")?;
        let source_level = text(original, "levelId")?;
        let matches: Vec<_> = stages
            .iter()
            .filter(|(_, s)| {
                s["difficulty"] == "NORMAL"
                    && s.get("zoneId")
                        .and_then(Value::as_str)
                        .and_then(|z| mapping.get(z))
                        .and_then(Value::as_str)
                        == Some(&current_id)
                    && s["code"].as_str() == Some(&source_code)
                    && s["levelId"]
                        .as_str()
                        .is_some_and(|v| v.eq_ignore_ascii_case(&source_level))
            })
            .collect();
        if matches.len() != 1 {
            return Err(invalid(format!(
                "cannot map script stage to current activity: {source_code}"
            )));
        }
        let mut doc = script.document.clone();
        doc["stage_name"] = json!(matches[0].0);
        rewritten.push(Script {
            id: script.id,
            document: doc,
        });
        if originals.insert(script.id, id).is_some() {
            return Err(invalid("duplicate script ID"));
        }
    }
    let wanted = rewritten
        .iter()
        .map(|s| text(&s.document, "stage_name"))
        .collect::<Result<Vec<_>>>()?;
    let definitions = stage_definitions(&catalog.stage_table, Some(&wanted))?;
    let selected = targets(&rewritten, &definitions)?;
    let mut resources = Nodes::new();
    let mut entries = vec![];
    let mut prefixes: BTreeMap<String, String> = BTreeMap::new();
    for target in selected {
        let d = &definitions[&target.game_stage_id];
        let region = text(&catalog.zone_table["zones"][&d.zone_id], "zoneNameSecond")?;
        if region.is_empty() {
            return Err(invalid("activity region has no navigable name"));
        }
        let prefix = if let Some(p) = prefixes.get(&d.zone_id) {
            p.clone()
        } else {
            let prefix = format!("Planner@Clearance{}", prefixes.len());
            prefixes.insert(d.zone_id.clone(), prefix.clone());
            let codes = zone_codes(catalog, &d.zone_id);
            private_graph::merge(
                &mut resources,
                &navigation_nodes(
                    &prefix,
                    &story.name,
                    region.trim_matches(['“', '”', '"']),
                    &codes,
                    &catalog.labels(&current_id)?,
                ),
            )?;
            prefix
        };
        entries.push(ClearanceTarget {
            filename: Some(format!("@file:clearance-{}.json", target.script_id)),
            script_stage_id: originals[&target.script_id].clone(),
            navigation: prefix,
            zone_id: d.zone_id.clone(),
            kind: TargetKind::Battle,
            prerequisites: vec![],
            formation_group: None,
            target,
        });
    }
    let scope = activity_scope(catalog, &current_id, Some(now))?;
    let attachments = scripts
        .iter()
        .map(|s| (format!("clearance-{}.json", s.id), s.document.clone()))
        .collect();
    Ok(PreparedClearance {
        plan: ClearancePlan {
            activity_id: current_id,
            activity_name: story.name.clone(),
            targets: entries,
            completed: BTreeSet::new(),
            required: scope.required,
            catalog_complete: scope.catalog_complete,
            catalog_commit: catalog.commit.clone(),
            available_from: story.window.starts_at,
            available_until: story.window.ends_at,
            selection: vec![],
            missing_copilots: vec![],
            before_task: None,
            reopen_operators: None,
            reopen_proxy_medicine: None,
            operator_roster: None,
        },
        attachments,
        resource_tasks: resources,
    })
}
fn zone_codes(catalog: &GameCatalog, zone: &str) -> Vec<String> {
    let mut codes = vec![];
    for s in catalog.stages().values() {
        if s["zoneId"].as_str() == Some(zone)
            && let Some(code) = s["code"].as_str().filter(|s| !s.is_empty())
            && !codes.iter().any(|c| c == code)
        {
            codes.push(code.into());
        }
    }
    codes
}
pub fn is_tutorial(stage: &Value) -> bool {
    let Some(code) = stage.get("code").and_then(Value::as_str) else {
        return false;
    };
    let Some((prefix, n)) = code.split_once("-TR-") else {
        return false;
    };
    !prefix.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_alphanumeric())
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
}
pub fn story_nodes(prefix: &str, code: &str) -> Nodes {
    private_graph::prefix(
        graph_assets::nodes("story", prefix, json!({"code":code})),
        prefix,
    )
}
pub fn add_tutorial_barriers(
    prepared: &mut PreparedClearance,
    catalog: &GameCatalog,
    now: i64,
) -> Result<()> {
    let id = prepared.plan.activity_id.clone();
    let tails = trailing_stories(catalog, &id)?;
    let stages = catalog.stages();
    let raid_to_normal: BTreeMap<_, _> = stages
        .iter()
        .filter(|(_, s)| s["difficulty"] == "NORMAL")
        .filter_map(|(id, s)| {
            s["hardStagedId"]
                .as_str()
                .map(|r| (r.to_string(), id.clone()))
        })
        .collect();
    fn story_deps(
        id: &str,
        catalog: &GameCatalog,
        activity: &str,
        tails: &BTreeSet<String>,
        raid_map: &BTreeMap<String, String>,
        visiting: &mut BTreeSet<String>,
    ) -> Result<BTreeSet<StageKey>> {
        if !visiting.insert(id.into()) {
            return Err(invalid("cyclic trailing-story prerequisites"));
        }
        let mut found = BTreeSet::new();
        for c in crate::catalog::unlock_conditions(&catalog.stages()[id])? {
            let parent = text(c, "stageId")?;
            let stage = catalog
                .stages()
                .get(&parent)
                .ok_or_else(|| invalid("missing story prerequisite metadata"))?;
            let zone = text(stage, "zoneId")?;
            if catalog.activity_table["zoneToActivity"][zone].as_str() != Some(activity) {
                continue;
            }
            if stage.get("isStoryOnly") == Some(&Value::Bool(true)) && !tails.contains(&parent) {
                found.extend(story_deps(
                    &parent, catalog, activity, tails, raid_map, visiting,
                )?);
            } else if stage["difficulty"] == "FOUR_STAR" {
                found.insert((
                    raid_map
                        .get(&parent)
                        .ok_or_else(|| invalid("story raid prerequisite has no normal mapping"))?
                        .clone(),
                    true,
                ));
            } else {
                found.insert((parent, false));
            }
        }
        visiting.remove(id);
        Ok(found)
    }
    let required: BTreeSet<_> = prepared
        .plan
        .required
        .iter()
        .filter(|(_, raid)| !*raid)
        .map(|(s, _)| s.clone())
        .collect();
    let present: BTreeSet<_> = prepared
        .plan
        .targets
        .iter()
        .map(|t| t.target.stage_id.clone())
        .collect();
    for tail in tails.intersection(&required) {
        if prepared.plan.completed.contains(&(tail.clone(), false)) || present.contains(tail) {
            continue;
        }
        let stage = &stages[tail];
        let zone = text(stage, "zoneId")?;
        let code = text(stage, "code")?;
        let region = text(&catalog.zone_table["zones"][&zone], "zoneNameSecond")?;
        if code.is_empty() || region.is_empty() {
            return Err(invalid("trailing story lacks navigable name or region"));
        }
        let prefix = format!("Planner@Story{}", prepared.plan.targets.len());
        private_graph::merge(
            &mut prepared.resource_tasks,
            &navigation_nodes(
                &prefix,
                &prepared.plan.activity_name,
                &region,
                &zone_codes(catalog, &zone),
                &catalog.labels(&id)?,
            ),
        )?;
        private_graph::merge(&mut prepared.resource_tasks, &story_nodes(&prefix, &code))?;
        let prerequisites = story_deps(
            tail,
            catalog,
            &id,
            &tails,
            &raid_to_normal,
            &mut BTreeSet::new(),
        )?
        .into_iter()
        .collect();
        prepared.plan.targets.push(ClearanceTarget {
            target: CopilotTarget {
                script_id: 0,
                stage_id: tail.clone(),
                code,
                is_raid: false,
                game_stage_id: tail.clone(),
            },
            filename: None,
            script_stage_id: tail.clone(),
            navigation: prefix,
            zone_id: zone,
            kind: TargetKind::TailStory,
            prerequisites,
            formation_group: None,
        });
    }
    let present: BTreeSet<_> = prepared
        .plan
        .targets
        .iter()
        .map(|t| (t.target.stage_id.clone(), t.target.is_raid))
        .collect();
    for (identifier, raid) in &prepared.plan.required {
        let stage = stages
            .get(identifier)
            .ok_or_else(|| invalid("required stage absent"))?;
        if *raid
            || !is_tutorial(stage)
            || prepared
                .plan
                .completed
                .contains(&(identifier.clone(), false))
            || present.contains(&(identifier.clone(), false))
        {
            continue;
        }
        let zone = text(stage, "zoneId")?;
        let validity = &catalog.zone_table["zoneValidInfo"][&zone];
        if !validity["startTs"].as_i64().is_some_and(|s| s <= now)
            || !validity["endTs"].as_i64().is_some_and(|e| now <= e)
            || catalog.stage_table["stageValidInfo"][identifier]["startTs"]
                .as_i64()
                .unwrap_or(0)
                > now
        {
            continue;
        }
        prepared.plan.targets.push(ClearanceTarget {
            target: CopilotTarget {
                script_id: 0,
                stage_id: identifier.clone(),
                code: text(stage, "code")?,
                is_raid: false,
                game_stage_id: identifier.clone(),
            },
            filename: None,
            script_stage_id: identifier.clone(),
            navigation: "Planner@TutorialStop".into(),
            zone_id: zone,
            kind: TargetKind::MissingTutorial,
            prerequisites: vec![],
            formation_group: None,
        });
    }
    let explicit: BTreeSet<_> = prepared
        .plan
        .targets
        .iter()
        .filter(|e| matches!(e.kind, TargetKind::TailStory))
        .map(|e| e.target.stage_id.clone())
        .collect();
    let mut entries = std::mem::take(&mut prepared.plan.targets);
    let mut ordered = vec![];
    while !entries.is_empty() {
        let pending: BTreeSet<_> = entries
            .iter()
            .map(|e| e.target.game_stage_id.clone())
            .collect();
        let mut index = None;
        for (i, e) in entries.iter().enumerate() {
            let deps = dependencies(
                &e.target.game_stage_id,
                stages,
                &explicit,
                &mut BTreeSet::new(),
            )?;
            if deps.is_disjoint(&pending) {
                index = Some(i);
                break;
            }
        }
        let index = index.ok_or_else(|| invalid("cyclic activity target dependency"))?;
        ordered.push(entries.remove(index));
    }
    if ordered.len() > 200 {
        return Err(invalid("automatic clearance exceeds 200 targets"));
    }
    prepared.plan.targets = ordered;
    Ok(())
}

fn dependencies(
    id: &str,
    stages: &serde_json::Map<String, Value>,
    explicit: &BTreeSet<String>,
    visiting: &mut BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    if !visiting.insert(id.into()) {
        return Err(invalid("cyclic activity unlock path"));
    }
    let mut found = BTreeSet::new();
    for c in crate::catalog::unlock_conditions(&stages[id])? {
        let parent = text(c, "stageId")?;
        let Some(stage) = stages.get(&parent) else {
            continue;
        };
        if stage["isStoryOnly"] == true && !explicit.contains(&parent) {
            found.extend(dependencies(&parent, stages, explicit, visiting)?);
        } else {
            found.insert(parent);
        }
    }
    visiting.remove(id);
    Ok(found)
}

/// The sorted plan can include single scripts that skip a missing predecessor.
/// Only retain stages reachable through recorded progress and earlier targets.
pub(crate) fn keep_reachable(plan: &mut ClearancePlan, catalog: &GameCatalog) -> Result<()> {
    let stages = catalog.stages();
    let mapping = &catalog.activity_table["zoneToActivity"];
    let explicit = trailing_stories(catalog, &plan.activity_id)?;
    let mut reachable: BTreeSet<_> = plan
        .completed
        .iter()
        .filter_map(|(id, raid)| {
            if *raid {
                stages
                    .get(id)?
                    .get("hardStagedId")?
                    .as_str()
                    .map(str::to_owned)
            } else {
                Some(id.clone())
            }
        })
        .collect();
    let required: BTreeSet<_> = plan.required.iter().cloned().collect();
    let mut retained = Vec::new();
    for target in std::mem::take(&mut plan.targets) {
        let stage = &target.target;
        let key = (stage.stage_id.clone(), stage.is_raid);
        if !required.contains(&key) || (stage.is_raid && !reachable.contains(&stage.stage_id)) {
            continue;
        }
        let prereqs = dependencies(
            &stage.game_stage_id,
            stages,
            &explicit,
            &mut BTreeSet::new(),
        )?;
        let blocked = prereqs.iter().any(|parent| {
            stages[parent]["zoneId"].as_str().is_some_and(|zone| {
                mapping[zone].as_str() == Some(&plan.activity_id) && !reachable.contains(parent)
            })
        });
        if blocked {
            continue;
        }
        if !matches!(target.kind, TargetKind::MissingTutorial) {
            reachable.insert(stage.game_stage_id.clone());
        }
        retained.push(target);
    }
    plan.targets = retained;
    Ok(())
}

/// Completed raids can be discovered even when no compatible battle script exists.
/// An incomplete probe without a script stops explicitly at execution time.
pub fn add_raid_probes(prepared: &mut PreparedClearance, catalog: &GameCatalog) -> Result<()> {
    let present: BTreeSet<_> = prepared
        .plan
        .targets
        .iter()
        .map(|t| (t.target.stage_id.clone(), t.target.is_raid))
        .collect();
    let missing: Vec<_> = prepared
        .plan
        .required
        .iter()
        .filter(|k| k.1 && !prepared.plan.completed.contains(*k) && !present.contains(*k))
        .cloned()
        .collect();
    for (id, _) in missing {
        let stage = &catalog.stages()[&id];
        let zone = text(stage, "zoneId")?;
        let region = text(&catalog.zone_table["zones"][&zone], "zoneNameSecond")?;
        let navigation = format!("Planner@RaidProbe{}", prepared.plan.targets.len());
        private_graph::merge(
            &mut prepared.resource_tasks,
            &navigation_nodes(
                &navigation,
                &prepared.plan.activity_name,
                region.trim_matches(['“', '”', '"']),
                &zone_codes(catalog, &zone),
                &catalog.labels(&prepared.plan.activity_id)?,
            ),
        )?;
        prepared.plan.targets.push(ClearanceTarget {
            target: CopilotTarget {
                script_id: 0,
                stage_id: id.clone(),
                code: text(stage, "code")?,
                is_raid: true,
                game_stage_id: text(stage, "hardStagedId")?,
            },
            filename: None,
            script_stage_id: id,
            navigation,
            zone_id: zone,
            kind: TargetKind::RaidProbe,
            prerequisites: vec![],
            formation_group: None,
        });
    }
    Ok(())
}
