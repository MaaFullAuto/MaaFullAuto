//! Daily 00:00 (Asia/Shanghai) automatic Arknights gacha upload scheduling & state.
use crate::Result;
use crate::skland_checkin::{auth_path_for, next_shanghai_midnight, shanghai_day};
use planner_core::config::Snapshot;
use planner_core::state::{FactChange, Store};
use serde_json::{Value, json};
use skland_api::{
    ArkGachaOutcome, AuthInfo, ClientOptions, DEFAULT_ARKGACHA_BASE, DEFAULT_ENDGACHA_BASE,
    EndGachaOutcome,
};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EndGachaState {
    pub status: String,
    pub queue_id: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct UploadOutcome {
    pub arkgacha: ArkGachaOutcome,
    pub endgacha: EndGachaState,
}

pub const NAMESPACE: &str = "arkgacha.upload";
pub const CONFIG_NAMESPACE: &str = "arkgacha.upload.config";
const CONFIG_KEY: &str = "global";
const RETRY_DELAY_SECS: i64 = 3600;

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
        if let Ok(Some(fact)) = store.fact(NAMESPACE, &profile.name)
            && fact.value["day"].as_str() == Some(today.as_str())
        {
            match fact.value["status"].as_str() {
                Some("uploaded") => continue,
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

pub fn record_result(
    store: &mut Store,
    profile: &str,
    day: &str,
    now: i64,
    result: std::result::Result<&UploadOutcome, &str>,
) -> planner_core::Result<()> {
    let expected = store.fact(NAMESPACE, profile)?.map(|f| f.version);
    let value = match result {
        Ok(outcome) => {
            let end_failed = outcome.endgacha.status == "failed";
            json!({
                "day": day,
                "status": if end_failed { "failed" } else { "uploaded" },
                "queue_id": outcome.arkgacha.queue_id,
                "endgacha": outcome.endgacha,
                "uploaded_at": now,
                "error": if end_failed { outcome.endgacha.error.clone() } else { None },
                "next_retry_at": if end_failed { Some(now.saturating_add(RETRY_DELAY_SECS)) } else { None },
            })
        }
        Err(error) => json!({
            "day": day,
            "status": "failed",
            "queue_id": null,
            "endgacha": null,
            "uploaded_at": now,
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
                "queue_id": today_fact.and_then(|f| f.value["queue_id"].as_str()),
                "endgacha": today_fact.and_then(|f| f.value.get("endgacha")).cloned().unwrap_or(Value::Null),
                "error": today_fact.and_then(|f| f.value["error"].as_str()),
                "uploaded_at": today_fact.and_then(|f| f.value["uploaded_at"].as_i64()),
            }));
        }
    }
    Ok(json!({
        "enabled": enabled,
        "day": today,
        "accounts": accounts,
    }))
}

static UPLOAD_GATE: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
const MIN_UPLOAD_GAP: std::time::Duration = std::time::Duration::from_secs(2);

pub fn run_profile_upload(
    auth_dir: &Path,
    profile: &str,
) -> std::result::Result<UploadOutcome, String> {
    // arkgacha.kwer.top / endgacha.kwer.top enforce a 1 req/s per-IP rate limit, so serialize uploads across accounts.
    let mut last_finished = UPLOAD_GATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(prev) = *last_finished {
        let elapsed = prev.elapsed();
        if elapsed < MIN_UPLOAD_GAP {
            std::thread::sleep(MIN_UPLOAD_GAP - elapsed);
        }
    }
    let result = run_profile_upload_inner(auth_dir, profile);
    *last_finished = Some(std::time::Instant::now());
    result
}

fn run_profile_upload_inner(
    auth_dir: &Path,
    profile: &str,
) -> std::result::Result<UploadOutcome, String> {
    let path = auth_path_for(auth_dir, profile);
    let mut auth = AuthInfo::from_file(&path).map_err(|e| format!("读取认证文件失败：{e}"))?;
    let before = (auth.token.clone(), auth.cred.clone());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("无法创建异步运行时：{e}"))?;
    let (arkgacha, endgacha) = rt.block_on(async {
        let arkgacha = auth
            .upload_arkgacha(ClientOptions::default(), DEFAULT_ARKGACHA_BASE)
            .await
            .map_err(|e| format!("ArkGacha 上传失败：{e}"))?;
        let endgacha = match auth
            .upload_endgacha(ClientOptions::default(), DEFAULT_ENDGACHA_BASE)
            .await
        {
            Ok(EndGachaOutcome::NoEndfieldAccount) => EndGachaState {
                status: "no_account".into(),
                queue_id: None,
                error: None,
            },
            Ok(EndGachaOutcome::Uploaded(out)) => EndGachaState {
                status: "uploaded".into(),
                queue_id: Some(out.queue_id),
                error: None,
            },
            Err(e) => EndGachaState {
                status: "failed".into(),
                queue_id: None,
                error: Some(format!("EndGacha 上传失败（存在终末地角色）：{e}")),
            },
        };
        Ok::<_, String>((arkgacha, endgacha))
    })?;
    if (auth.token.as_ref(), auth.cred.as_ref()) != (before.0.as_ref(), before.1.as_ref()) {
        let _ = persist_auth(&path, &auth);
    }
    Ok(UploadOutcome { arkgacha, endgacha })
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
