use crate::{Result, invalid, object, text};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
pub type StageKey = (String, bool);

/// The hot-update story name can omit the game catalog's replica suffix.
pub fn matches_story(row: &Value, story: &crate::activity::SideStory) -> bool {
    let Some(name) = row["name"].as_str() else {
        return false;
    };
    if !crate::activity::is_ss_reopen(&story.key) {
        return name == story.name;
    }
    row["isReplicate"] == true
        && (name == story.name || name.strip_suffix("·复刻") == Some(story.name.as_str()))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(try_from = "Value")]
pub struct GameCatalog {
    pub commit: String,
    pub stage_table: Value,
    pub zone_table: Value,
    pub activity_table: Value,
}
impl TryFrom<Value> for GameCatalog {
    type Error = crate::Error;
    fn try_from(v: Value) -> Result<Self> {
        let commit = text(&v, "commit")?;
        if commit.len() != 40
            || !commit
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid("game catalog must have one frozen Git commit"));
        }
        for (k, field) in [
            ("stage_table", "stages"),
            ("zone_table", "zones"),
            ("activity_table", "basicInfo"),
            ("activity_table", "zoneToActivity"),
        ] {
            object(
                v.get(k)
                    .and_then(|v| v.get(field))
                    .ok_or_else(|| invalid(format!("{k}.{field}")))?,
            )?;
        }
        Ok(Self {
            commit,
            stage_table: v["stage_table"].clone(),
            zone_table: v["zone_table"].clone(),
            activity_table: v["activity_table"].clone(),
        })
    }
}
impl GameCatalog {
    pub fn stages(&self) -> &serde_json::Map<String, Value> {
        self.stage_table["stages"].as_object().expect("validated")
    }
    pub fn labels(&self, id: &str) -> Result<Vec<String>> {
        let mut labels = vec![text(&self.activity_table["basicInfo"][id], "name")?];
        for (zone, owner) in object(&self.activity_table["zoneToActivity"])? {
            if owner.as_str() == Some(id)
                && let Some(label) = self.zone_table["zones"][zone]["zoneNameSecond"].as_str()
            {
                let label = label.trim_matches(['“', '”', '"', ' ']);
                if !label.is_empty() && !labels.iter().any(|v| v == label) {
                    labels.push(label.into());
                }
            }
        }
        Ok(labels)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivityScope {
    pub zones: Vec<String>,
    pub required: Vec<StageKey>,
    pub catalog_complete: bool,
    pub all_regions_from: Option<i64>,
    pub all_regions_until: Option<i64>,
}
impl ActivityScope {
    pub(crate) fn all_stages_window(&self, catalog: &GameCatalog) -> Option<std::ops::Range<i64>> {
        if !self.catalog_complete || self.required.is_empty() {
            return None;
        }
        let mut start = self.all_regions_from?;
        let mut end = self.all_regions_until?;
        for (id, raid) in &self.required {
            let id = if *raid {
                catalog.stages().get(id)?["hardStagedId"].as_str()?
            } else {
                id.as_str()
            };
            if let Some(window) = catalog.stage_table["stageValidInfo"].get(id) {
                start = start.max(window["startTs"].as_i64()?);
                let stage_end = window["endTs"].as_i64()?;
                if stage_end != -1 {
                    end = end.min(stage_end.checked_add(1)?);
                }
            }
        }
        (start < end).then_some(start..end)
    }
}
pub fn trailing_stories(catalog: &GameCatalog, id: &str) -> Result<BTreeSet<String>> {
    let zones: BTreeSet<_> = object(&catalog.activity_table["zoneToActivity"])?
        .iter()
        .filter(|(_, owner)| owner.as_str() == Some(id))
        .map(|(k, _)| k.as_str())
        .collect();
    let normal: BTreeMap<_, _> = catalog
        .stages()
        .iter()
        .filter(|(_, v)| {
            v.get("difficulty").and_then(Value::as_str) == Some("NORMAL")
                && v.get("zoneId")
                    .and_then(Value::as_str)
                    .is_some_and(|z| zones.contains(z))
        })
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    let mut children: BTreeMap<&str, Vec<&str>> = normal.keys().map(|id| (*id, vec![])).collect();
    for (id, stage) in &normal {
        for condition in unlock_conditions(stage)? {
            let parent = condition
                .get("stageId")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("story prerequisite ID"))?;
            if normal
                .get(parent)
                .is_some_and(|p| p["zoneId"] == stage["zoneId"])
            {
                children.get_mut(parent).unwrap().push(id);
            }
        }
    }
    fn before<'a>(
        id: &'a str,
        normal: &BTreeMap<&str, &Value>,
        children: &BTreeMap<&str, Vec<&'a str>>,
        memo: &mut BTreeMap<&'a str, bool>,
        visiting: &mut BTreeSet<&'a str>,
    ) -> Result<bool> {
        if visiting.contains(id) {
            return Err(invalid("cyclic activity story path"));
        }
        if let Some(found) = memo.get(id) {
            return Ok(*found);
        }
        visiting.insert(id);
        let mut found = false;
        for child in &children[id] {
            if normal[child].get("isStoryOnly") == Some(&Value::Bool(true)) {
                found |= before(child, normal, children, memo, visiting)?;
            } else {
                found = true;
            }
        }
        visiting.remove(id);
        memo.insert(id, found);
        Ok(found)
    }
    let mut output = BTreeSet::new();
    let mut memo = BTreeMap::new();
    for (id, stage) in &normal {
        if stage.get("isStoryOnly") == Some(&Value::Bool(true))
            && !before(id, &normal, &children, &mut memo, &mut BTreeSet::new())?
        {
            output.insert(id.to_string());
        }
    }
    Ok(output)
}
pub fn activity_scope(catalog: &GameCatalog, id: &str, now: Option<i64>) -> Result<ActivityScope> {
    activity_scope_with_rules(catalog, id, now, false)
}

/// Reopen completion uses numbered stages in the main region and the explicit EX-8 raid.
pub fn ss_reopen_scope(catalog: &GameCatalog, id: &str, now: Option<i64>) -> Result<ActivityScope> {
    activity_scope_with_rules(catalog, id, now, true)
}

fn reopen_stage(stage: &Value) -> Option<bool> {
    if stage["isStoryOnly"] == true || stage["difficulty"] != "NORMAL" {
        return None;
    }
    let code = stage["code"].as_str()?;
    let prefix = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric());
    if let Some(activity) = code.strip_suffix("-EX-8") {
        return prefix(activity).then_some(true);
    }
    let (activity, number) = code.split_once('-')?;
    (prefix(activity) && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()))
        .then_some(false)
}

fn activity_scope_with_rules(
    catalog: &GameCatalog,
    id: &str,
    now: Option<i64>,
    reopen: bool,
) -> Result<ActivityScope> {
    let mut zones: Vec<_> = object(&catalog.activity_table["zoneToActivity"])?
        .iter()
        .filter(|(_, v)| v.as_str() == Some(id))
        .filter(|(zone, _)| {
            !reopen
                || catalog.stages().values().any(|stage| {
                    stage["zoneId"].as_str() == Some(zone.as_str()) && reopen_stage(stage).is_some()
                })
        })
        .map(|(k, _)| k.clone())
        .collect();
    zones.sort();
    let tails = if reopen {
        BTreeSet::new()
    } else {
        trailing_stories(catalog, id)?
    };
    let mut complete = !zones.is_empty();
    let mut reopen_ex8 = 0;
    let mut reopen_normal = false;
    let (mut starts, mut ends, mut required) = (vec![], vec![], vec![]);
    for zone in &zones {
        let validity = &catalog.zone_table["zoneValidInfo"][zone];
        let start = validity["startTs"].as_i64();
        let end = validity["endTs"].as_i64();
        if let Some((start, end)) = start.zip(end).filter(|(s, e)| *s > 0 && *e > *s) {
            starts.push(start);
            ends.push(
                end.checked_add(1)
                    .ok_or_else(|| invalid("region end overflow"))?,
            );
        } else {
            complete = false;
        }
        let normal: Vec<_> = catalog
            .stages()
            .iter()
            .filter(|(_, s)| {
                s["zoneId"].as_str() == Some(zone) && s["difficulty"].as_str() == Some("NORMAL")
            })
            .collect();
        if normal.is_empty() {
            complete = false;
        }
        for (identifier, stage) in normal {
            if stage.get("isStoryOnly") == Some(&Value::Bool(true)) && !tails.contains(identifier) {
                continue;
            }
            let reopen_raid = if reopen {
                let Some(raid) = reopen_stage(stage) else {
                    continue;
                };
                reopen_normal |= !raid;
                raid
            } else {
                false
            };
            let window = catalog
                .stage_table
                .get("stageValidInfo")
                .and_then(|v| v.get(identifier));
            let opened = now.is_none_or(|now| {
                start.is_some_and(|s| s <= now)
                    && end.is_some_and(|e| now <= e)
                    && window.is_none_or(|w| w["startTs"].as_i64().is_some_and(|s| s <= now))
            });
            if opened && !reopen_raid {
                required.push((identifier.clone(), false));
            }
            let needs_raid = !reopen || reopen_raid;
            let raid = needs_raid
                .then(|| stage.get("hardStagedId"))
                .flatten()
                .filter(|v| !v.is_null());
            if needs_raid && (stage.get("hardStagedId").is_none() || reopen && raid.is_none()) {
                complete = false;
            }
            if let Some(raid) = raid {
                reopen_ex8 += usize::from(reopen);
                let target = raid.as_str().and_then(|r| catalog.stages().get(r));
                if !target.is_some_and(|v| {
                    v["zoneId"].as_str() == Some(zone) && v["difficulty"] == "FOUR_STAR"
                }) {
                    complete = false;
                }
                if opened {
                    required.push((identifier.clone(), true));
                }
            }
            if let Some(window) = window {
                if let Some(start) = window["startTs"].as_i64() {
                    starts.push(start);
                } else {
                    complete = false;
                }
            }
        }
    }
    required.sort();
    Ok(ActivityScope {
        zones,
        required,
        catalog_complete: complete && (!reopen || reopen_normal && reopen_ex8 == 1),
        all_regions_from: starts.into_iter().max(),
        all_regions_until: ends.into_iter().min(),
    })
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Region {
    pub zone_id: String,
    pub name: Option<String>,
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub status: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActivityRegions {
    pub key: String,
    pub activity_id: Option<String>,
    pub regions: Vec<Region>,
    pub regions_known: bool,
    pub catalog_commit: String,
}
pub fn activity_regions(
    activity: &crate::activity::ActivityData,
    catalog: &GameCatalog,
    now: i64,
) -> Result<Vec<ActivityRegions>> {
    let mut output = vec![];
    for story in &activity.side_stories {
        let matches: Vec<_> = object(&catalog.activity_table["basicInfo"])?
            .values()
            .filter(|v| {
                matches_story(v, story)
                    && v["startTime"]
                        .as_i64()
                        .is_some_and(|s| s < story.window.ends_at)
                    && v["endTime"]
                        .as_i64()
                        .is_some_and(|e| e >= story.window.starts_at)
            })
            .collect();
        let mut result = ActivityRegions {
            key: story.key.clone(),
            activity_id: None,
            regions: vec![],
            regions_known: false,
            catalog_commit: catalog.commit.clone(),
        };
        if matches.len() == 1 {
            let id = text(matches[0], "id")?;
            result.activity_id = Some(id.clone());
            for (zone, owner) in object(&catalog.activity_table["zoneToActivity"])? {
                if owner.as_str() != Some(&id) {
                    continue;
                }
                let v = &catalog.zone_table["zoneValidInfo"][zone];
                let valid = v["startTs"]
                    .as_i64()
                    .zip(v["endTs"].as_i64())
                    .filter(|(s, e)| *s > 0 && *e > *s);
                let (starts_at, ends_at, status) = if let Some((s, e)) = valid {
                    let e = e
                        .checked_add(1)
                        .ok_or_else(|| invalid("region end overflow"))?;
                    (
                        Some(s),
                        Some(e),
                        if now < s {
                            "upcoming"
                        } else if now >= e {
                            "ended"
                        } else {
                            "active"
                        },
                    )
                } else {
                    (None, None, "unknown")
                };
                result.regions.push(Region {
                    zone_id: zone.clone(),
                    name: catalog.zone_table["zones"][zone]["zoneNameSecond"]
                        .as_str()
                        .map(str::to_owned),
                    starts_at,
                    ends_at,
                    status: status.into(),
                });
            }
            result.regions_known =
                !result.regions.is_empty() && result.regions.iter().all(|r| r.status != "unknown");
        }
        output.push(result);
    }
    Ok(output)
}

pub(crate) fn unlock_conditions(stage: &Value) -> Result<&[Value]> {
    match stage.get("unlockCondition") {
        None => Ok(&[]),
        Some(v) => v
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| invalid("unlockCondition must be an array")),
    }
}

/// Classify an Arknights elite/skill upgrade material (`30xxx`/`31xxx`, 5 digits) into `"T1"`..`"T5"`.
/// Returns `None` for non-upgrade items such as chips, carbons, skill summaries, or base materials.
pub fn material_tier_key(item_id: &str, item: Option<&Value>) -> Option<&'static str> {
    let bytes = item_id.as_bytes();
    if bytes.len() != 5
        || !bytes.iter().all(u8::is_ascii_digit)
        || !(item_id.starts_with("30") || item_id.starts_with("31"))
    {
        return None;
    }
    if let Some(rarity) = item.and_then(|v| v.get("rarity")).and_then(Value::as_str) {
        return match rarity {
            "TIER_1" => Some("T1"),
            "TIER_2" => Some("T2"),
            "TIER_3" => Some("T3"),
            "TIER_4" => Some("T4"),
            "TIER_5" => Some("T5"),
            _ => None,
        };
    }
    match bytes[4] {
        b'1' => Some("T1"),
        b'2' => Some("T2"),
        b'3' => Some("T3"),
        b'4' => Some("T4"),
        b'5' => Some("T5"),
        _ => None,
    }
}

/// Resolve human-facing configuration against the same frozen item table as the run.
/// Numeric IDs are used by normalized internal execution definitions.
pub fn resolve_schedule_items(
    schedule: &planner_core::config::Schedule,
    table: &Value,
) -> Result<planner_core::config::Schedule> {
    fn resolve(table: &Value, name: &str) -> Result<String> {
        if !name.is_empty() && name.bytes().all(|c| c.is_ascii_digit()) {
            return Ok(name.into());
        }
        let items = table
            .get("items")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("frozen item table required for configured material names"))?;
        let matches: Vec<_> = items
            .iter()
            .filter(|(_, v)| v["name"] == name)
            .map(|(id, _)| id.clone())
            .collect();
        if matches.len() != 1 {
            return Err(invalid(format!(
                "unknown or ambiguous material name: {name}"
            )));
        }
        Ok(matches[0].clone())
    }
    let mut schedule = schedule.clone();
    let mut seen_chips = BTreeSet::new();
    for (name, _) in &mut schedule.inventory.chips.0 {
        let id = resolve(table, name)?;
        if !planner_core::config::CHIP_ITEM_IDS.contains(&id.as_str()) {
            return Err(invalid(format!(
                "configured target is not a directly dropped chip: {name}"
            )));
        }
        if !seen_chips.insert(id.clone()) {
            return Err(invalid("duplicate configured chip identity"));
        }
        *name = id;
    }
    let mut resolved_materials = BTreeMap::new();
    for (key, target) in &schedule.inventory.materials {
        let resolved_key = if matches!(key.as_str(), "T1" | "T2" | "T3" | "T4" | "T5") {
            key.clone()
        } else {
            resolve(table, key)?
        };
        if resolved_materials.insert(resolved_key, *target).is_some() {
            return Err(invalid("duplicate inventory material identity"));
        }
    }
    schedule.inventory.materials = resolved_materials;
    for task in &mut schedule.tasks {
        if let Some(stages) = &mut task.material_stages {
            let mut seen = BTreeSet::new();
            for (name, _) in &mut stages.0 {
                let id = resolve(table, name)?;
                if !seen.insert(id.clone()) {
                    return Err(invalid("duplicate fight material_stages identity"));
                }
                *name = id;
            }
        }
    }
    Ok(schedule)
}
