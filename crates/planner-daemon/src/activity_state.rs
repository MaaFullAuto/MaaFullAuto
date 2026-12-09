//! Expire current activity facts from trusted game-table deadlines, never from
//! omission in a network response. Immutable execution history is untouched.
use crate::Result;
use planner_core::state::{FactChange, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
const LEDGERS: [&str; 6] = [
    "ledger.stage",
    "ledger.reopen",
    "ledger.shop",
    "ledger.reward",
    "ledger.navigation",
    "ledger.roi",
];
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Lifetime {
    pub activity_id: String,
    pub starts_at: i64,
    pub ends_at: i64,
}
pub fn catalog_windows(table: &Value) -> Vec<Lifetime> {
    table["basicInfo"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|row| {
            let id = row["id"].as_str()?;
            let start = row["startTime"].as_i64()?;
            let battle = row["endTime"].as_i64()?;
            // Without the reward/shop deadline we cannot establish full expiry.
            let reward = row["rewardEndTime"].as_i64()?;
            let end = battle.max(reward).checked_add(1)?;
            (row["hasStage"] == true && !id.is_empty() && start > 0 && end > start).then(|| {
                Lifetime {
                    activity_id: id.into(),
                    starts_at: start,
                    ends_at: end,
                }
            })
        })
        .collect()
}
fn referenced(store: &Store) -> Result<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    for namespace in LEDGERS {
        for (_, fact) in store.facts(namespace)? {
            if let Some(id) = fact.value["activity_id"].as_str() {
                ids.insert(id.into());
            }
        }
    }
    Ok(ids)
}
pub fn remember(
    store: &Store,
    windows: &[Lifetime],
    scopes: &[planner_planning::daily::PreparationActivityScope],
) -> Result<Vec<FactChange>> {
    let mut referenced = referenced(store)?;
    referenced.extend(scopes.iter().flat_map(|s| s.activity_ids.iter().cloned()));
    let mut out = vec![];
    for window in windows
        .iter()
        .filter(|w| referenced.contains(&w.activity_id))
    {
        if window.starts_at <= 0 || window.ends_at <= window.starts_at {
            return Err("invalid activity lifetime".into());
        }
        let key = planner_core::config::revision(&serde_json::to_vec(&(
            &window.activity_id,
            window.starts_at,
        ))?);
        let previous = store.fact("activity.lifetime", &key)?;
        let end = previous
            .as_ref()
            .and_then(|f| f.value["ends_at"].as_i64())
            .unwrap_or(0)
            .max(window.ends_at);
        let value =
            json!({"activity_id":window.activity_id,"starts_at":window.starts_at,"ends_at":end});
        if previous.as_ref().is_some_and(|f| f.value == value) {
            continue;
        }
        out.push(FactChange {
            namespace: "activity.lifetime".into(),
            key,
            expected: previous.map(|f| f.version),
            value: Some(value),
        });
    }
    Ok(out)
}
fn protect(value: &Value, ids: &mut BTreeSet<String>) {
    match value {
        Value::Object(m) => {
            if let Some(id) = m.get("activity_id").and_then(Value::as_str) {
                ids.insert(id.into());
            }
            if let Some(list) = m.get("activity_ids").and_then(Value::as_array) {
                ids.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            for v in m.values() {
                protect(v, ids);
            }
        }
        Value::Array(a) => {
            for v in a {
                protect(v, ids);
            }
        }
        _ => (),
    }
}
pub fn collect(store: &mut Store, now: i64) -> Result<(usize, Option<i64>)> {
    collect_with_assets(store, now, None)
}
pub fn collect_with_assets(
    store: &mut Store,
    now: i64,
    cache: Option<&Path>,
) -> Result<(usize, Option<i64>)> {
    let windows = store.facts("activity.lifetime")?;
    let mut deadlines = BTreeMap::<String, i64>::new();
    for (_, fact) in &windows {
        let window: Lifetime = serde_json::from_value(fact.value.clone())?;
        deadlines
            .entry(window.activity_id)
            .and_modify(|end| *end = (*end).max(window.ends_at))
            .or_insert(window.ends_at);
    }
    let next = deadlines.values().copied().filter(|at| *at > now).min();
    let mut expired: BTreeSet<_> = deadlines
        .into_iter()
        .filter(|(_, end)| *end <= now)
        .map(|(id, _)| id)
        .collect();
    if !expired.is_empty() {
        let mut protected = BTreeSet::new();
        for namespace in ["execution", "maintenance.operation", "daily.occurrence"] {
            for (_, fact) in store.facts(namespace)? {
                protect(&fact.value, &mut protected);
            }
        }
        expired.retain(|id| !protected.contains(id));
    }
    if let Some(cache) = cache {
        planner_assets::prepare::retire_activities(cache, &expired)?;
    }
    let mut changes = vec![];
    for namespace in LEDGERS {
        if expired.is_empty() && namespace != "ledger.roi" {
            continue;
        }

        for (key, fact) in store.facts(namespace)? {
            // Old ROI rows had no activity identity. Retire that rebuildable
            // cache once, rather than guessing ownership from a content hash.
            let old_roi = namespace == "ledger.roi" && fact.value["activity_id"].as_str().is_none();
            if old_roi
                || fact.value["activity_id"]
                    .as_str()
                    .is_some_and(|id| expired.contains(id))
            {
                changes.push(FactChange {
                    namespace: namespace.into(),
                    key,
                    expected: Some(fact.version),
                    value: None,
                });
            }
        }
    }
    for (key, fact) in windows {
        if fact.value["activity_id"]
            .as_str()
            .is_some_and(|id| expired.contains(id))
        {
            changes.push(FactChange {
                namespace: "activity.lifetime".into(),
                key,
                expected: Some(fact.version),
                value: None,
            });
        }
    }
    let count = changes.len();
    store.commit_control(&changes, &[], &[])?;
    Ok((count, next))
}
