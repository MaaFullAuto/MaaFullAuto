//! Configuration views, default initialization, and validated atomic edits.
use crate::protocol::{ApiError, Code, Reply};
use planner_core::config::{self, Snapshot};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) fn error(code: Code, message: &str) -> ApiError {
    ApiError::new(code, message)
}

pub(crate) fn invalid() -> ApiError {
    error(Code::InvalidRequest, "invalid request")
}

pub(crate) fn string<'a>(v: &'a Value, k: &str) -> Result<&'a str, ApiError> {
    v[k].as_str().ok_or_else(invalid)
}

pub(crate) fn check_fields(params: &Value, allowed: &[&str]) -> Result<(), ApiError> {
    if params
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
    {
        Ok(())
    } else {
        Err(invalid())
    }
}

#[cfg(windows)]
pub(crate) fn check_paths(config_path: &Path, state_dir: &Path) -> Result<(), ApiError> {
    if !config_path.is_absolute() || !state_dir.is_absolute() {
        return Err(invalid());
    }
    for path in [config_path, state_dir] {
        if let Some(ancestor) = path.ancestors().find(|ancestor| ancestor.exists()) {
            planner_runtime::cache::reject_reparse(ancestor)
                .map_err(|_| error(Code::InvalidRequest, "reparse paths are not accepted"))?;
        }
    }
    Ok(())
}

pub(crate) fn missing_online_configuration() -> ApiError {
    error(
        Code::Conflict,
        "配置文件缺失，但后台仍在运行；请先停止后台再恢复默认配置",
    )
}

pub(crate) fn invalid_online_configuration() -> ApiError {
    error(Code::InvalidConfig, "daemon configuration invalid")
}

#[cfg(any(windows, test))]
pub(crate) fn initialize_config(
    config_path: &Path,
    auth_dir: Option<&Path>,
) -> Result<(), ApiError> {
    let parent = config_path.parent().ok_or_else(invalid)?;
    std::fs::create_dir_all(parent).map_err(|_| {
        error(
            Code::Unavailable,
            "backend unavailable; inspect actual daemon state",
        )
    })?;
    let auth = auth_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| parent.join("auth"));
    if !auth.is_absolute() {
        return Err(invalid());
    }
    let paths = json!({"auth_directory":auth,"runtime_directory":parent.join("runtimes")});
    let content = format!(
        "{}\n{}",
        toml::to_string(&paths).map_err(|_| invalid())?,
        config::workspace::DEFAULT_CONFIG
    );
    // Publish a complete default file in one atomic move; never overwrite another writer.
    config::create_default(config_path, &content)?;
    Ok(())
}

pub(crate) fn web_policy_defaults() -> &'static Value {
    static POLICY: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
        let daemon: config::workspace::Daemon =
            toml::from_str(config::workspace::DEFAULT_CONFIG).expect("valid daemon template");
        let table = toml::Value::try_from(&daemon.policy).expect("valid policy table");
        config::toml_value_to_json(&table).expect("valid JSON policy defaults")
    });
    &POLICY
}

pub(crate) fn assemble_snapshot(
    snapshot: &Snapshot,
    orphan_profiles: &BTreeSet<String>,
    mut overview: impl FnMut(&str) -> Option<Value>,
) -> Reply {
    let documents =
        config::workspace::Documents::decode(&snapshot.content).map_err(|_| invalid())?;
    let mut daemon_configuration: toml::Table =
        toml::from_str(documents.daemon.trim_start_matches('\u{feff}')).map_err(|_| invalid())?;
    daemon_configuration.remove("planning");
    let daemon_configuration =
        config::toml_table_to_json(&daemon_configuration).map_err(|_| invalid())?;
    let planning = documents.planning()?;
    let mut profiles = Vec::with_capacity(snapshot.config.profiles.len());
    for profile in &snapshot.config.profiles {
        let raw = &documents.accounts[&profile.name];
        let account: config::workspace::Account =
            toml::from_str(raw.trim_start_matches('\u{feff}')).map_err(|_| invalid())?;
        let account_json = toml::Value::try_from(&account)
            .ok()
            .and_then(|v| config::toml_value_to_json(&v).ok())
            .ok_or_else(invalid)?;
        let auth_path = snapshot
            .config
            .skland
            .auth_dir
            .join(format!("{}.json", profile.name));
        let mut view = json!({
            "id": profile.name,
            "name": profile.name,
            "characterName": profile.character_name.as_deref().unwrap_or_default(),
            "emulatorName": profile.emulator_name(),
            "savedAuthPath": auth_path.is_file().then_some(auth_path),
            "enabled": profile.enabled,
            "client": account.client,
            "schemes": account_json.get("schemes").cloned().unwrap_or_else(|| json!([])),
            "configuration": account_json,
            "lastLogin": null,
            "lastResult": null,
            "history": [],
            "logs": []
        });
        if let Some(value) = overview(&profile.name) {
            view["lastLogin"] = value["lastLogin"]
                .as_i64()
                .and_then(|timestamp| chrono::DateTime::from_timestamp(timestamp, 0))
                .map(|time| Value::String(time.to_rfc3339()))
                .unwrap_or(Value::Null);
            view["lastResult"] = value["lastResult"].clone();
            view["runs"] = value["runs"].clone();
        }
        profiles.push(view);
    }
    Ok(json!({
        "revision": snapshot.revision,
        "profiles": profiles,
        "orphanProfiles": orphan_profiles,
        "planning": planning,
        "policyDefaults": web_policy_defaults(),
        "settings": {
            "configuration": daemon_configuration,
            "muMuPath": snapshot.config.mumu.path,
            "runtimeDirectory": snapshot.config.maa_core.directory,
            "authDirectory": snapshot.config.skland.auth_dir,
            "maintenance": snapshot.config.game_update.enabled,
            "maintenanceTime": snapshot.config.game_update.time,
            "cleanup": snapshot.config.cleanup.enabled
        }
    }))
}

fn check_auth_directory(previous: &Snapshot, parsed: &Snapshot) -> Result<(), ApiError> {
    let old = &previous.config.skland.auth_dir;
    let new = &parsed.config.skland.auth_dir;
    if old != new
        && previous.config.profiles.iter().any(|profile| {
            let filename = format!("{}.json", profile.name);
            old.join(&filename).is_file() && !new.join(&filename).is_file()
        })
    {
        return Err(error(
            Code::Conflict,
            "new auth directory is missing an existing account credential; authenticate there first",
        ));
    }
    Ok(())
}

pub(crate) struct ConfigurationSave {
    pub snapshot: Snapshot,
    pub identity_change: Option<(String, Option<String>)>,
    pub schedule_renames: BTreeMap<String, String>,
}

fn renames(params: &Value, field: &str) -> Result<BTreeMap<String, String>, ApiError> {
    match params.get(field) {
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| invalid()),
        None => Ok(BTreeMap::new()),
    }
}
fn validate_renames<'a, 'b>(
    changes: &BTreeMap<String, String>,
    before: impl Iterator<Item = &'a str>,
    after: impl Iterator<Item = &'b str>,
) -> Result<(), ApiError> {
    let before: BTreeSet<_> = before.collect();
    let after: BTreeSet<_> = after.collect();
    let mut targets = BTreeSet::new();
    for (old, new) in changes {
        if !before.contains(old.as_str())
            || !after.contains(new.as_str())
            || old == new
            || !targets.insert(new)
            || (before.contains(new.as_str()) && !changes.contains_key(new))
        {
            return Err(error(
                Code::Conflict,
                "重命名来源不存在、目标名称重复或已被占用",
            ));
        }
    }
    Ok(())
}

pub(crate) fn full_configuration_save(
    previous: &Snapshot,
    path: &Path,
    method: &str,
    params: &Value,
) -> Result<ConfigurationSave, ApiError> {
    let mut documents =
        config::workspace::Documents::decode(&previous.content).map_err(|_| invalid())?;
    let mut fields = params.clone();
    let expected = fields
        .as_object_mut()
        .ok_or_else(invalid)?
        .remove("expected_revision");
    if (method == "planning.save"
        || fields["detach_removed_schemes"] == true
        || fields.get("scheme_renames").is_some())
        && expected.is_none()
    {
        return Err(error(Code::InvalidRequest, "expected_revision is required"));
    }
    if let Some(revision) = expected
        && revision.as_str().ok_or_else(invalid)? != previous.revision
    {
        return Err(error(Code::Conflict, "configuration revision changed"));
    }
    let params = &fields;
    let mut schedule_renames = BTreeMap::new();
    let identity_change = match method {
        "planning.save" => {
            check_fields(params, &["planning", "schedule_renames"])?;
            schedule_renames = renames(params, "schedule_renames")?;
            let mut planning: config::workspace::Planning =
                serde_json::from_value(params["planning"].clone()).map_err(|_| invalid())?;
            if !schedule_renames.is_empty() {
                validate_renames(
                    &schedule_renames,
                    previous.config.queues.iter().map(|q| q.id.as_str()),
                    planning.schedules.iter().map(|e| e.id.as_str()),
                )?;
            }
            planning.append_members();
            documents.set_planning(&planning)?;
            None
        }
        "settings.save" => {
            check_fields(params, &["settings"])?;
            let mut settings: toml::Table =
                serde_json::from_value(params["settings"].clone()).map_err(|_| invalid())?;
            if settings.contains_key("planning") {
                return Err(error(
                    Code::InvalidRequest,
                    "edit planning with planning.save",
                ));
            }
            let mut daemon: toml::Table =
                toml::from_str(documents.daemon.trim_start_matches('\u{feff}'))
                    .map_err(|_| invalid())?;
            if let Some(planning) = daemon.remove("planning") {
                settings.insert("planning".into(), planning);
            }
            documents.daemon = toml::to_string_pretty(&settings).map_err(|_| invalid())?;
            None
        }
        "profile.delete" => {
            check_fields(params, &["name", "orphanOnly"])?;
            let name = string(params, "name")?;
            let orphan_only = params
                .get("orphanOnly")
                .map(|v| v.as_bool().ok_or_else(invalid))
                .transpose()?
                .unwrap_or(false);
            if orphan_only {
                if documents.accounts.contains_key(name) {
                    return Err(error(
                        Code::Conflict,
                        "profile configuration has been restored",
                    ));
                }
            } else {
                documents
                    .accounts
                    .remove(name)
                    .ok_or_else(|| error(Code::NotFound, "profile not found"))?;
                edit_profile_planning(&mut documents, name, None, None, &BTreeMap::new())?;
            }
            Some((name.into(), None))
        }
        "profile.save" => {
            check_fields(
                params,
                &[
                    "originalName",
                    "copyFrom",
                    "profile",
                    "savedAuthPath",
                    "detach_removed_schemes",
                    "scheme_renames",
                ],
            )?;
            let scheme_renames = renames(params, "scheme_renames")?;
            let detach = params
                .get("detach_removed_schemes")
                .map(|value| value.as_bool().ok_or_else(invalid))
                .transpose()?
                .unwrap_or(false);
            let profile: config::workspace::Account =
                serde_json::from_value(params["profile"].clone()).map_err(|_| invalid())?;
            let original: Option<String> =
                serde_json::from_value(params["originalName"].clone()).map_err(|_| invalid())?;
            let copy_from: Option<String> =
                serde_json::from_value(params["copyFrom"].clone()).map_err(|_| invalid())?;
            let saved_auth_path: Option<String> =
                serde_json::from_value(params["savedAuthPath"].clone()).map_err(|_| invalid())?;
            if (original.is_some() && copy_from.is_some())
                || (original.is_none() && !scheme_renames.is_empty())
            {
                return Err(invalid());
            }
            if documents.accounts.keys().any(|other| {
                other.eq_ignore_ascii_case(&profile.name) && original.as_ref() != Some(other)
            }) {
                return Err(error(Code::Conflict, "profile name already exists"));
            }
            if let Some(source) = copy_from
                && !documents.accounts.contains_key(&source)
            {
                return Err(error(Code::NotFound, "profile not found"));
            }
            if let Some(saved) = saved_auth_path {
                let verified_profile = original.as_deref().unwrap_or(&profile.name);
                let expected = previous
                    .config
                    .skland
                    .auth_dir
                    .join(format!("{verified_profile}.json"));
                if !saved.eq_ignore_ascii_case(&expected.to_string_lossy()) || !expected.is_file() {
                    return Err(error(
                        Code::Conflict,
                        "verified authentication path does not match configured auth directory",
                    ));
                }
            }
            if let Some(name) = &original {
                let raw = documents
                    .accounts
                    .remove(name)
                    .ok_or_else(|| error(Code::NotFound, "profile not found"))?;
                if !scheme_renames.is_empty() {
                    let prior: config::workspace::Account =
                        toml::from_str(raw.trim_start_matches('\u{feff}'))
                            .map_err(|_| invalid())?;
                    validate_renames(
                        &scheme_renames,
                        prior.schemes.iter().map(|s| s.id.as_str()),
                        profile.schemes.iter().map(|s| s.id.as_str()),
                    )?;
                }
                if detach || name != &profile.name || !scheme_renames.is_empty() {
                    edit_profile_planning(
                        &mut documents,
                        name,
                        Some(&profile.name),
                        detach.then_some(profile.schemes.as_slice()),
                        &scheme_renames,
                    )?;
                }
            }
            documents.accounts.insert(
                profile.name.clone(),
                toml::to_string_pretty(&profile).map_err(|_| invalid())?,
            );
            original
                .filter(|name| *name != profile.name)
                .map(|old| (old, Some(profile.name)))
        }
        _ => return Err(invalid()),
    };
    let snapshot = Snapshot::from_documents(&documents, path).map_err(|e| match e {
        planner_core::Error::Invalid(message) => error(Code::InvalidConfig, &message),
        _ => error(Code::InvalidConfig, "configuration validation failed"),
    })?;
    if method == "settings.save" {
        check_auth_directory(previous, &snapshot)?;
    }
    Ok(ConfigurationSave {
        snapshot,
        identity_change,
        schedule_renames,
    })
}

fn edit_profile_planning(
    documents: &mut config::workspace::Documents,
    old: &str,
    new: Option<&str>,
    retained_schemes: Option<&[config::workspace::Scheme]>,
    scheme_renames: &BTreeMap<String, String>,
) -> Result<(), ApiError> {
    let previous = documents.planning()?;
    let mut planning = previous.clone();
    for member in planning.schedules.iter_mut().flat_map(|e| &mut e.members) {
        if member.account == old
            && let Some(new_id) = scheme_renames.get(&member.scheme)
        {
            member.scheme.clone_from(new_id);
        }
    }
    if let Some(schemes) = retained_schemes {
        for entry in &mut planning.schedules {
            entry
                .members
                .retain(|m| m.account != old || schemes.iter().any(|s| s.id == m.scheme));
        }
    }
    if new != Some(old) {
        planning.edit_account(old, new);
    }
    if planning != previous {
        documents.set_planning(&planning)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
