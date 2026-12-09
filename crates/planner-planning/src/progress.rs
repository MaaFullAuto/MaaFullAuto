//! Treat Skland zone counts as non-raid progress in normal, EX and S regions.
//! Verified execution facts supplement Skland; per-rerun execution facts have a separate scope.
use crate::{
    activity::ActivityData,
    catalog::{GameCatalog, StageKey},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NormalZoneCompletion {
    pub activity_id: String,
    pub zone_id: String,
    pub catalog_commit: String,
    pub stage_ids: Vec<String>,
    pub cleared: u64,
    pub total: u64,
    pub observed_at: i64,
}
fn region(code: &str) -> Option<&str> {
    let parts: Vec<_> = code.split('-').collect();
    let (number, region) = match parts.as_slice() {
        [prefix, n] if !prefix.is_empty() => (*n, "normal"),
        [prefix, "TR" | "ST", n] if !prefix.is_empty() => (*n, "normal"),
        [prefix, region @ ("EX" | "S"), n] if !prefix.is_empty() => (*n, *region),
        _ => return None,
    };
    (!number.is_empty() && number.bytes().all(|c| c.is_ascii_digit())).then_some(region)
}
// A count identifies concrete stages only while unlock prerequisites force one
// next stage. Never sort by display code: story/tutorial nodes interleave battles.
fn ordered_prefix(stages: &[(&String, &Value)], count: u64) -> Option<Vec<String>> {
    let ids: BTreeSet<_> = stages.iter().map(|(id, _)| id.as_str()).collect();
    let mut remaining = BTreeMap::<String, BTreeSet<String>>::new();
    for (id, stage) in stages {
        let mut parents = BTreeSet::new();
        for condition in stage["unlockCondition"].as_array()? {
            let parent = condition["stageId"].as_str()?;
            if !matches!(
                condition["completeState"].as_str(),
                Some("PASS" | "COMPLETE")
            ) {
                return None;
            }
            if ids.contains(parent) {
                parents.insert(parent.into());
            }
        }
        remaining.insert((*id).clone(), parents);
    }
    let mut prefix = vec![];
    for _ in 0..count {
        let ready: Vec<_> = remaining
            .iter()
            .filter(|(_, parents)| parents.is_empty())
            .map(|(id, _)| id.clone())
            .collect();
        let [next] = ready.as_slice() else {
            return None;
        };
        remaining.remove(next);
        for parents in remaining.values_mut() {
            parents.remove(next);
        }
        prefix.push(next.clone());
    }
    Some(prefix)
}
pub fn observe(
    catalog: &GameCatalog,
    activity: &ActivityData,
    player: &Value,
    observed_at: i64,
    now: i64,
) -> Vec<NormalZoneCompletion> {
    let Some(rows) = player["activity"].as_array() else {
        return vec![];
    };
    let active: BTreeSet<_> = catalog.activity_table["basicInfo"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, basic)| {
            activity
                .active_side_stories(now)
                .any(|story| crate::catalog::matches_story(basic, story))
        })
        .map(|(id, _)| id.as_str())
        .collect();
    let mut zones = BTreeMap::<(&str, &str), Vec<&Value>>::new();
    for row in rows {
        let Some(id) = row["actId"].as_str().filter(|id| active.contains(id)) else {
            continue;
        };
        for zone in row["zones"].as_array().into_iter().flatten() {
            if let Some(zone_id) = zone["zoneId"].as_str() {
                zones.entry((id, zone_id)).or_default().push(zone);
            }
        }
    }
    let mut output = vec![];
    for ((id, zone), reports) in zones {
        let [report] = reports.as_slice() else {
            continue;
        }; // conflicting/duplicate rows are not proof
        let (Some(cleared), Some(total)) = (
            report["clearedStage"].as_u64(),
            report["totalStage"].as_u64(),
        ) else {
            continue;
        };
        if total == 0
            || cleared == 0
            || cleared > total
            || catalog.activity_table["zoneToActivity"][zone].as_str() != Some(id)
        {
            continue;
        }
        let stages: Vec<_> = catalog
            .stages()
            .iter()
            .filter(|(_, stage)| stage["zoneId"] == zone && stage["difficulty"] == "NORMAL")
            .collect();
        if stages.len() as u64 != total
            || stages.iter().any(|(sid, s)| {
                s["stageId"].as_str() != Some(sid.as_str())
                    || s["code"].as_str().and_then(region).is_none()
            })
        {
            continue;
        }
        // A zone cannot mix ordinary, EX and S layouts; that would make count
        // semantics uncertain even if the number happens to match.
        if stages
            .iter()
            .filter_map(|(_, s)| s["code"].as_str().and_then(region))
            .collect::<BTreeSet<_>>()
            .len()
            != 1
        {
            continue;
        }
        let stage_ids = if cleared == total {
            stages.iter().map(|(id, _)| (*id).clone()).collect()
        } else {
            let Some(prefix) = ordered_prefix(&stages, cleared) else {
                continue;
            };
            prefix
        };
        output.push(NormalZoneCompletion {
            activity_id: id.into(),
            zone_id: zone.into(),
            catalog_commit: catalog.commit.clone(),
            stage_ids,
            cleared,
            total,
            observed_at,
        });
    }
    output
}
pub fn extend(
    completed: &mut BTreeMap<String, BTreeSet<StageKey>>,
    observations: &[NormalZoneCompletion],
) {
    for proof in observations {
        completed
            .entry(proof.activity_id.clone())
            .or_default()
            .extend(proof.stage_ids.iter().cloned().map(|id| (id, false)));
    }
}

/// A verified execution during one specific rerun, distinct from historical clearance.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReopenCompletion {
    pub activity_id: String,
    pub stage_id: String,
    pub is_raid: bool,
    pub available_from: i64,
    pub available_until: i64,
}

/// Historical Skland counts and raid badges cannot satisfy rerun repeat objectives.
pub fn apply_reopen_runs(
    completed: &mut BTreeMap<String, BTreeSet<StageKey>>,
    catalog: &GameCatalog,
    activity: &ActivityData,
    runs: &[ReopenCompletion],
    now: i64,
) -> crate::Result<()> {
    for story in activity
        .active_side_stories(now)
        .filter(|story| crate::activity::is_ss_reopen(&story.key))
    {
        let matches: Vec<_> = crate::object(&catalog.activity_table["basicInfo"])?
            .values()
            .filter(|row| {
                crate::catalog::matches_story(row, story)
                    && row["startTime"].as_i64().is_some_and(|start| start <= now)
                    && row["endTime"].as_i64().is_some_and(|end| now <= end)
            })
            .collect();
        let [row] = matches.as_slice() else {
            return Err(crate::invalid("rerun instance is not uniquely associated"));
        };
        let id = crate::text(row, "id")?;
        let scope = crate::catalog::ss_reopen_scope(catalog, &id, Some(now))?;
        let done = runs
            .iter()
            .filter(|run| {
                run.activity_id == id
                    && run.available_from == story.window.starts_at
                    && run.available_until == story.window.ends_at
                    && scope
                        .required
                        .contains(&(run.stage_id.clone(), run.is_raid))
            })
            .map(|run| (run.stage_id.clone(), run.is_raid))
            .collect();
        completed.insert(id, done);
    }
    Ok(())
}
