//! Minimal explicit model inputs; never uploads anything or packages a whole export.
use crate::{Result, invalid, prepare::SnapshotPin, safe, sha256};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Requirement {
    pub task: String,
    pub assets: Vec<String>,
}
fn valid_core_version(value: &str) -> bool {
    let value = value.strip_prefix('v').unwrap_or(value);
    let parts = value.splitn(3, '.').collect::<Vec<_>>();
    parts.len() == 3
        && parts[..2]
            .iter()
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        && parts[2].bytes().next().is_some_and(|b| b.is_ascii_digit())
}
pub fn package(
    pin: &SnapshotPin,
    resources: &[&Path],
    requirements: &[Requirement],
    core_version: &str,
    budget: u64,
    output: &Path,
) -> Result<Value> {
    if resources.is_empty()
        || resources.len() > 16
        || requirements.is_empty()
        || requirements.len() > 100
        || budget == 0
        || budget > 1024 * 1024 * 1024
        || !valid_core_version(core_version)
        || core_version.len() > 100
        || !core_version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(invalid(
            "explicit core version/resources/requirements/budget required",
        ));
    }
    let mut tables = BTreeMap::<String, Value>::new();
    let mut hashes = vec![];
    let mut total = 0;
    for resource in resources {
        safe::no_links(resource)?;
        let paths = if resource.join("tasks").is_dir() {
            safe::files(&resource.join("tasks"), 64 * 1024 * 1024, 512)?
                .into_iter()
                .filter(|(n, _)| n.ends_with(".json"))
                .map(|(_, p)| p)
                .collect::<Vec<_>>()
        } else if resource.join("tasks.json").is_file() {
            vec![resource.join("tasks.json")]
        } else {
            vec![]
        };
        if paths.is_empty() {
            return Err(invalid("Core task resources required"));
        }
        for path in paths {
            safe::no_links(&path)?;
            let size = path.metadata()?.len();
            total += size;
            if total > 64 * 1024 * 1024 || size > 16 * 1024 * 1024 {
                return Err(invalid("Core tables budget"));
            }
            let bytes = fs::read(path)?;
            hashes.push(sha256(&bytes));
            let table: Value = serde_json::from_slice(&bytes)?;
            let table = table
                .as_object()
                .ok_or_else(|| invalid("empty/invalid Core table"))?;
            for (name, node) in table {
                if !node.is_object() {
                    return Err(invalid("Core task node"));
                }
                let previous = tables.entry(name.clone()).or_insert(json!({}));
                previous
                    .as_object_mut()
                    .unwrap()
                    .extend(node.as_object().unwrap().clone());
            }
        }
    }
    fn provided(
        name: &str,
        tables: &BTreeMap<String, Value>,
        visiting: &mut BTreeSet<String>,
    ) -> Result<Option<String>> {
        if visiting.len() > 256 || !visiting.insert(name.into()) {
            return Err(invalid("Core inheritance cycle"));
        }
        let result = if let Some(node) = tables.get(name) {
            let inherited = if let Some(base) = node.get("baseTask") {
                let base = base.as_str().ok_or_else(|| invalid("Core baseTask type"))?;
                Some(
                    provided(base, tables, visiting)?
                        .ok_or_else(|| invalid("Core base missing"))?,
                )
            } else {
                None
            };
            Some(
                node["algorithm"]
                    .as_str()
                    .map(str::to_owned)
                    .or(inherited)
                    .unwrap_or_else(|| "MatchTemplate".into()),
            )
        } else if let Some((_, base)) = name.split_once('@') {
            provided(base, tables, visiting)?
                .filter(|a| matches!(a.as_str(), "OcrDetect" | "JustReturn"))
        } else {
            None
        };
        visiting.remove(name);
        Ok(result)
    }
    let mut seen = BTreeSet::new();
    let mut missing = vec![];
    let mut skipped = vec![];
    let mut selected = BTreeSet::new();
    for requirement in requirements {
        if requirement.task.is_empty()
            || requirement.task.len() > 180
            || !requirement
                .task
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_@-".contains(&b))
            || !seen.insert(&requirement.task)
            || requirement.assets.is_empty()
            || requirement.assets.len() > 1000
        {
            return Err(invalid("invalid or duplicate missing-task requirement"));
        }
        let mut aliases = BTreeSet::new();
        for id in &requirement.assets {
            safe::relative(id)?;
            if id.len() > 512 || !aliases.insert(id) {
                return Err(invalid("invalid explicit asset ID"));
            }
        }
        if provided(&requirement.task, &tables, &mut BTreeSet::new())?.is_some() {
            skipped.push(&requirement.task);
        } else {
            missing.push(requirement);
            selected.extend(requirement.assets.iter().cloned());
        }
    }
    if missing.is_empty() {
        return Ok(json!({"status":"not_needed","asset_count":0,"skipped_tasks":skipped}));
    }
    if selected.len() > 1000 {
        return Err(invalid("selected assets budget"));
    }
    let mut blobs = BTreeMap::new();
    let mut assets = vec![];
    let mut bytes = 0;
    for id in selected {
        let data = pin.read(&id)?;
        let hash = sha256(&data);
        if !blobs.contains_key(&hash) {
            bytes += data.len() as u64;
            if bytes > budget {
                return Err(invalid("selected input budget"));
            }
            blobs.insert(hash.clone(), data.clone());
        }
        assets.push(
            json!({"id":id,"path":format!("images/{hash}.png"),"sha256":hash,"size":data.len()}),
        );
    }
    let packet = json!({"status":"selected_inputs","activity_id":pin.manifest.source["activity_id"],"res_version":pin.prepared.res_version,"bundle_hash":pin.manifest.source["export_key"],"core_version":core_version,"source_manifest_sha256":sha256(&serde_json::to_vec(&pin.manifest)?),"core_tables_sha256":sha256(&serde_json::to_vec(&hashes)?),"core_table_count":hashes.len(),"requirements":missing,"assets":assets,"frames":[],"required_strata":[]});
    let raw = serde_json::to_vec(&packet)?;
    let identity = sha256(&raw);
    let ready = serde_json::to_vec(&json!({"identity":identity}))?;
    if bytes + raw.len() as u64 + ready.len() as u64 > budget {
        return Err(invalid("package metadata exceeds budget"));
    }
    safe::no_links(output)?;
    let parent = output
        .parent()
        .ok_or_else(|| invalid("package parent missing"))?;
    fs::create_dir_all(parent)?;
    if output.exists() {
        return Err(invalid("package output already exists"));
    }
    let temp = tempfile::Builder::new()
        .prefix(".package-")
        .tempdir_in(parent)?;
    for (hash, data) in blobs {
        safe::write(&temp.path().join(format!("images/{hash}.png")), &data)?;
    }
    safe::write(&temp.path().join("workspace.json"), &raw)?;
    safe::write(&temp.path().join("READY"), &ready)?;
    fs::rename(temp.path(), output)?;
    Ok(packet)
}
