//! Daily 00:00 (Asia/Shanghai) Skland attendance check-in for configured accounts.
use crate::Result;
use chrono::{FixedOffset, TimeZone};
use planner_core::config::Snapshot;
use planner_core::state::{FactChange, Store};
use serde_json::{Value, json};
use skland_api::{AuthInfo, CheckinOutcome, ClientOptions};
use std::collections::BTreeSet;
use std::path::Path;

pub const NAMESPACE: &str = "skland.checkin";
pub const CONFIG_NAMESPACE: &str = "skland.checkin.config";
const CONFIG_KEY: &str = "global";
const RETRY_DELAY_SECS: i64 = 3600;

fn shanghai_offset() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("UTC+8 offset is valid")
}

pub fn shanghai_day(now: i64) -> String {
    let tz = shanghai_offset();
    tz.timestamp_opt(now, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".into())
}

pub fn next_shanghai_midnight(now: i64) -> i64 {
    let shifted = now.saturating_add(8 * 3600);
    let next_day = shifted.div_euclid(86_400).saturating_add(1);
    next_day.saturating_mul(86_400).saturating_sub(8 * 3600)
}

pub fn is_enabled(store: &Store) -> bool {
    store
        .fact(CONFIG_NAMESPACE, CONFIG_KEY)
        .ok()
        .flatten()
        .and_then(|f| f.value["enabled"].as_bool())
        .unwrap_or(true)
}

pub fn set_enabled(store: &mut Store, enabled: bool) -> planner_core::Result<bool> {
    let expected = store.fact(CONFIG_NAMESPACE, CONFIG_KEY)?.map(|f| f.version);
    Store::commit_control(
        store,
        &[FactChange {
            namespace: CONFIG_NAMESPACE.into(),
            key: CONFIG_KEY.into(),
            expected,
            value: Some(json!({ "enabled": enabled })),
        }],
        &[],
        &[],
    )?;
    Ok(enabled)
}

pub fn auth_path_for(auth_dir: &Path, profile: &str) -> std::path::PathBuf {
    auth_dir.join(format!("{profile}.json"))
}

pub fn due_profiles(
    store: &Store,
    snapshot: &Snapshot,
    now: i64,
    inflight: &BTreeSet<String>,
) -> Vec<String> {
    if !is_enabled(store) {
        return Vec::new();
    }
    let today = shanghai_day(now);
    let mut due = Vec::new();
    for profile in &snapshot.config.profiles {
        if !profile.enabled || inflight.contains(&profile.name) {
            continue;
        }
        if !auth_path_for(&snapshot.config.skland.auth_dir, &profile.name).is_file() {
            continue;
        }
        let fact = store.fact(NAMESPACE, &profile.name).ok().flatten();
        if let Some(fact) = fact
            && fact.value["day"].as_str() == Some(today.as_str())
        {
            match fact.value["status"].as_str() {
                Some("checked_in" | "already_checked_in") => continue,
                Some("failed") => {
                    let retry_at = fact.value["next_retry_at"].as_i64().unwrap_or(i64::MAX);
                    if retry_at > now {
                        continue;
                    }
                }
                _ => {}
            }
        }
        due.push(profile.name.clone());
    }
    due
}

pub fn next_wake(store: &Store, snapshot: Option<&Snapshot>, now: i64) -> Option<i64> {
    let snapshot = snapshot?;
    if !is_enabled(store) {
        return None;
    }
    let has_any =
        snapshot.config.profiles.iter().any(|p| {
            p.enabled && auth_path_for(&snapshot.config.skland.auth_dir, &p.name).is_file()
        });
    if !has_any {
        return None;
    }
    let today = shanghai_day(now);
    let mut earliest = next_shanghai_midnight(now);
    for profile in &snapshot.config.profiles {
        if !profile.enabled
            || !auth_path_for(&snapshot.config.skland.auth_dir, &profile.name).is_file()
        {
            continue;
        }
        if let Ok(Some(fact)) = store.fact(NAMESPACE, &profile.name) {
            if fact.value["day"].as_str() == Some(today.as_str()) {
                if fact.value["status"].as_str() == Some("failed")
                    && let Some(retry_at) = fact.value["next_retry_at"].as_i64()
                {
                    earliest = earliest.min(retry_at);
                }
            } else {
                return Some(now);
            }
        } else {
            return Some(now);
        }
    }
    Some(earliest)
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EndfieldCheckinState {
    pub status: String,
    pub awards: Vec<skland_api::CheckinAward>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ProfileCheckinOutcome {
    pub arknights: CheckinOutcome,
    pub endfield: EndfieldCheckinState,
}

pub fn record_result(
    store: &mut Store,
    profile: &str,
    day: &str,
    now: i64,
    result: std::result::Result<&ProfileCheckinOutcome, &str>,
) -> planner_core::Result<()> {
    let expected = store.fact(NAMESPACE, profile)?.map(|f| f.version);
    let value = match result {
        Ok(outcome) => {
            let endfield_failed = outcome.endfield.status == "failed";
            let status = if endfield_failed {
                "failed"
            } else if outcome.arknights.already_checked_in {
                "already_checked_in"
            } else {
                "checked_in"
            };
            json!({
                "day": day,
                "status": status,
                "awards": outcome.arknights.awards,
                "endfield": outcome.endfield,
                "checked_at": now,
                "error": if endfield_failed { outcome.endfield.error.clone() } else { None },
                "next_retry_at": if endfield_failed { Some(now.saturating_add(RETRY_DELAY_SECS)) } else { None },
            })
        }
        Err(error) => json!({
            "day": day,
            "status": "failed",
            "awards": [],
            "endfield": null,
            "checked_at": now,
            "error": error,
            "next_retry_at": now.saturating_add(RETRY_DELAY_SECS),
        }),
    };
    Store::commit_control(
        store,
        &[FactChange {
            namespace: NAMESPACE.into(),
            key: profile.into(),
            expected,
            value: Some(value),
        }],
        &[],
        &[],
    )?;
    Ok(())
}

pub fn status_view(
    store: &Store,
    snapshot: Option<&Snapshot>,
    now: i64,
) -> planner_core::Result<Value> {
    let today = shanghai_day(now);
    let enabled = is_enabled(store);
    let mut accounts = Vec::new();
    if let Some(snapshot) = snapshot {
        for profile in &snapshot.config.profiles {
            let auth_configured =
                auth_path_for(&snapshot.config.skland.auth_dir, &profile.name).is_file();
            let fact = store.fact(NAMESPACE, &profile.name)?;
            let today_fact = fact
                .as_ref()
                .filter(|f| f.value["day"].as_str() == Some(today.as_str()));
            accounts.push(json!({
                "profile": profile.name,
                "enabled": profile.enabled,
                "auth_configured": auth_configured,
                "day": today,
                "status": today_fact
                    .and_then(|f| f.value["status"].as_str())
                    .unwrap_or(if auth_configured { "pending" } else { "no_auth" }),
                "awards": today_fact
                    .and_then(|f| f.value["awards"].as_array())
                    .cloned()
                    .unwrap_or_default(),
                "endfield": today_fact.and_then(|f| f.value.get("endfield")).cloned().unwrap_or(Value::Null),
                "error": today_fact.and_then(|f| f.value["error"].as_str()),
                "checked_at": today_fact.and_then(|f| f.value["checked_at"].as_i64()),
            }));
        }
    }
    Ok(json!({
        "enabled": enabled,
        "day": today,
        "accounts": accounts,
    }))
}

pub fn run_profile_checkin(
    auth_dir: &Path,
    profile: &str,
    character: Option<&str>,
    now: i64,
) -> std::result::Result<ProfileCheckinOutcome, String> {
    let path = auth_path_for(auth_dir, profile);
    let mut auth = AuthInfo::from_file(&path).map_err(|e| format!("读取森空岛认证失败：{e}"))?;
    let before = (auth.token.clone(), auth.cred.clone());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("无法创建异步运行时：{e}"))?;
    let outcome = rt.block_on(async {
        let mut client = auth
            .full_auth(ClientOptions::default())
            .await
            .map_err(|e| format!("森空岛登录验证失败：{e}"))?;
        let bindings = client
            .binding_list(Some("arknights"))
            .await
            .map_err(|e| format!("获取森空岛角色列表失败：{e}"))?;
        let binding = skland_api::Binding::select(&bindings, character)
            .map_err(|e| format!("未找到匹配的明日方舟角色绑定：{e}"))?;
        let arknights = client
            .checkin_if_needed(&binding.uid, now)
            .await
            .map_err(|e| format!("森空岛明日方舟签到接口失败：{e}"))?;
        let endfield = match client.endfield_roles().await {
            Ok(roles) if roles.is_empty() => EndfieldCheckinState {
                status: "no_account".into(),
                awards: Vec::new(),
                error: None,
            },
            Ok(roles) => {
                let mut any_signed = false;
                let mut awards = Vec::new();
                let mut errors = Vec::new();
                for role in roles {
                    match client.checkin_endfield_if_needed(&role).await {
                        Ok(res) => {
                            if !res.already_checked_in {
                                any_signed = true;
                                awards.extend(res.awards);
                            }
                        }
                        Err(e) => {
                            errors.push(format!("终末地角色 {} 签到失败：{e}", role.nickname));
                        }
                    }
                }
                if !errors.is_empty() {
                    EndfieldCheckinState {
                        status: "failed".into(),
                        awards,
                        error: Some(errors.join("；")),
                    }
                } else {
                    EndfieldCheckinState {
                        status: if any_signed {
                            "checked_in"
                        } else {
                            "already_checked_in"
                        }
                        .into(),
                        awards,
                        error: None,
                    }
                }
            }
            Err(e) => EndfieldCheckinState {
                status: "failed".into(),
                awards: Vec::new(),
                error: Some(format!("获取终末地角色列表失败：{e}")),
            },
        };
        Ok::<_, String>(ProfileCheckinOutcome {
            arknights,
            endfield,
        })
    })?;
    if (auth.token.as_ref(), auth.cred.as_ref()) != (before.0.as_ref(), before.1.as_ref()) {
        let _ = persist_auth(&path, &auth);
    }
    Ok(outcome)
}

fn persist_auth(path: &Path, auth: &AuthInfo) -> Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    #[cfg(windows)]
    crate::security::protect(temp.path())?;
    serde_json::to_writer_pretty(&mut temp, auth)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shanghai_day_and_midnight_follow_utc_plus_eight() {
        // 2026-12-07 15:59:59 UTC == 2026-12-07 23:59:59 UTC+8
        let before = 1_796_659_199;
        assert_eq!(shanghai_day(before), "2026-12-07");
        assert_eq!(next_shanghai_midnight(before), before + 1);
        assert_eq!(shanghai_day(before + 1), "2026-12-08");
    }
}
