//! All six tables are fetched from exactly one immutable Git commit.
use crate::{Result, check, get, get_with_timeout, invalid, safe, sha256};
use planner_planning::catalog::GameCatalog;
use planner_runtime::cancellation::Cancellation;
use planner_runtime::http::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{fs, path::Path};
const REPOSITORY: &str = "ArknightsAssets/ArknightsGamedata";
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Catalog {
    pub game: GameCatalog,
    pub campaign_table: Value,
    pub building_data: Value,
    pub item_table: Value,
    pub hashes: std::collections::BTreeMap<String, String>,
}
pub fn load(client: &dyn Client, cache: &Path, cancel: &Cancellation) -> Result<Catalog> {
    let commit = latest_commit(client, cancel)?;
    load_commit(client, cache, &commit, cancel)
}
pub fn latest_commit(client: &dyn Client, cancel: &Cancellation) -> Result<String> {
    let commit: Value = serde_json::from_slice(&get(
        client,
        &format!("https://api.github.com/repos/{REPOSITORY}/git/ref/heads/master"),
        1024 * 1024,
        cancel,
        true,
    )?)?;
    if commit.pointer("/object/type").and_then(Value::as_str) != Some("commit") {
        return Err(invalid("catalog branch does not resolve to a commit"));
    }
    let commit = commit["object"]["sha"]
        .as_str()
        .ok_or_else(|| invalid("missing catalog commit"))?;
    Ok(commit.to_owned())
}
pub fn load_commit(
    client: &dyn Client,
    cache: &Path,
    commit: &str,
    cancel: &Cancellation,
) -> Result<Catalog> {
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("invalid frozen catalog commit"));
    }
    let root = cache.join("stage-catalog");
    let _lock = safe::lock(&root)?;
    let path = root.join(format!("{commit}.json"));
    safe::no_links(&path)?;
    check(cancel)?;
    if path.exists() {
        if path.metadata()?.len() > 200 * 1024 * 1024 {
            return Err(invalid("catalog cache budget"));
        }
        let catalog: Catalog = serde_json::from_slice(&fs::read(&path)?)?;
        validate(&catalog, commit)?;
        return Ok(catalog);
    }
    let mut tables = std::collections::BTreeMap::new();
    let mut hashes = std::collections::BTreeMap::new();
    for name in [
        "stage_table",
        "zone_table",
        "activity_table",
        "campaign_table",
        "building_data",
        "item_table",
    ] {
        let data = get_with_timeout(
            client,
            &format!(
                "https://raw.githubusercontent.com/{REPOSITORY}/{commit}/cn/gamedata/excel/{name}.json"
            ),
            32 * 1024 * 1024,
            cancel,
            true,
            std::time::Duration::from_secs(120),
        ).map_err(|error|invalid(format!("game table {name}: {error}")))?;
        let value: Value = serde_json::from_slice(&data)?;
        if !value.is_object() {
            return Err(invalid("game table is not object"));
        }
        // Store canonical hashes so cached tables are verified independently of transport formatting.
        hashes.insert(name.into(), sha256(&serde_json::to_vec(&value)?));
        tables.insert(name, value);
    }
    let game = GameCatalog::try_from(
        json!({"commit":commit,"stage_table":tables["stage_table"],"zone_table":tables["zone_table"],"activity_table":tables["activity_table"]}),
    )?;
    let result = Catalog {
        game,
        campaign_table: tables.remove("campaign_table").unwrap(),
        building_data: tables.remove("building_data").unwrap(),
        item_table: tables.remove("item_table").unwrap(),
        hashes,
    };
    validate(&result, commit)?;
    check(cancel)?;
    let temp = tempfile::Builder::new()
        .prefix(".catalog-")
        .tempfile_in(&root)?;
    fs::write(temp.path(), serde_json::to_vec(&result)?)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(result)
}

/// Load `climb_tower_table.json` at the frozen Git commit, caching it alongside the catalog.
pub fn load_climb_tower(
    client: &dyn Client,
    cache: &Path,
    commit: &str,
    cancel: &Cancellation,
) -> Result<Value> {
    if commit.len() != 40
        || !commit
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("invalid frozen catalog commit"));
    }
    let root = cache.join("stage-catalog");
    let _lock = safe::lock(&root)?;
    let path = root.join(format!("{commit}-climb-tower.json"));
    safe::no_links(&path)?;
    check(cancel)?;
    if path.exists() {
        if path.metadata()?.len() > 32 * 1024 * 1024 {
            return Err(invalid("climb_tower_table cache budget"));
        }
        let value: Value = serde_json::from_slice(&fs::read(&path)?)?;
        if value.is_object() {
            return Ok(value);
        }
    }
    let data = get_with_timeout(
        client,
        &format!(
            "https://raw.githubusercontent.com/{REPOSITORY}/{commit}/cn/gamedata/excel/climb_tower_table.json"
        ),
        32 * 1024 * 1024,
        cancel,
        true,
        std::time::Duration::from_secs(120),
    )
    .map_err(|error| invalid(format!("game table climb_tower_table: {error}")))?;
    let value: Value = serde_json::from_slice(&data)?;
    if !value.is_object() {
        return Err(invalid("game table climb_tower_table is not object"));
    }
    check(cancel)?;
    let temp = tempfile::Builder::new()
        .prefix(".climb-tower-")
        .tempfile_in(&root)?;
    fs::write(temp.path(), serde_json::to_vec(&value)?)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(value)
}

fn validate(catalog: &Catalog, commit: &str) -> Result<()> {
    if catalog.game.commit != commit {
        return Err(invalid("catalog version mismatch"));
    }
    GameCatalog::try_from(serde_json::to_value(&catalog.game)?)?;
    for (name, value) in [
        ("stage_table", &catalog.game.stage_table),
        ("zone_table", &catalog.game.zone_table),
        ("activity_table", &catalog.game.activity_table),
        ("campaign_table", &catalog.campaign_table),
        ("building_data", &catalog.building_data),
        ("item_table", &catalog.item_table),
    ] {
        if !value.is_object()
            || catalog.hashes.get(name) != Some(&sha256(&serde_json::to_vec(value)?))
        {
            return Err(invalid("catalog cached table hash mismatch"));
        }
    }
    Ok(())
}
