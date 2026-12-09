//! Ephemeral `work/` sandboxes, human-readable `diagnostics/` failure bundles,
//! and retention sweeping across disk and SQLite state.
use chrono::{DateTime, FixedOffset, Utc};
use planner_core::{config::Cleanup, state::Store};
use planner_runtime::cache::reject_reparse;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub const WORK_DIR: &str = "work";
pub const DIAGNOSTICS_DIR: &str = "diagnostics";
pub const DAILY_INPUTS_DIR: &str = "daily-inputs";
pub const LEGACY_OPERATIONS_DIR: &str = "operations";

pub fn work_root(state_dir: &Path, id: &str) -> PathBuf {
    state_dir.join(WORK_DIR).join(id)
}

pub fn daily_inputs_root(state_dir: &Path, occurrence_id: &str) -> PathBuf {
    state_dir.join(DAILY_INPUTS_DIR).join(occurrence_id)
}

#[derive(Debug, Clone, Default)]
pub struct FinalizeOutcome {
    pub diagnostic_dir: Option<PathBuf>,
    pub callback_logs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskSweepReport {
    pub work_removed: usize,
    pub diagnostics_removed: usize,
    #[serde(default)]
    pub daily_inputs_removed: usize,
    pub legacy_operations_removed: usize,
}

#[cfg(test)]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SweepReport {
    pub work_removed: usize,
    pub diagnostics_removed: usize,
    pub daily_inputs_removed: usize,
    pub legacy_operations_removed: usize,
    pub database: planner_core::state::CleanupReport,
}

fn safe_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        fallback.into()
    } else {
        trimmed.into()
    }
}

fn format_shanghai_stamp(now: i64) -> String {
    let offset = FixedOffset::east_opt(8 * 3600).expect("UTC+8 valid");
    DateTime::<Utc>::from_timestamp(now, 0)
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        .with_timezone(&offset)
        .format("%Y-%m-%d_%H%M%S")
        .to_string()
}

fn move_or_copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    reject_reparse(src).map_err(std::io::Error::other)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

fn remove_dir_safe(path: &Path) {
    if !path.exists() {
        return;
    }
    if reject_reparse(path).is_err() {
        return;
    }
    let _ = fs::remove_dir_all(path);
}

fn collect_screenshots(root: &Path, out: &mut Vec<PathBuf>) {
    if !root.is_dir() || reject_reparse(root).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if reject_reparse(&path).is_err() {
            continue;
        }
        if path.is_dir() {
            collect_screenshots(&path, out);
        } else if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg")
                })
        {
            out.push(path);
            if out.len() >= 32 {
                return;
            }
        }
    }
}

/// Archive diagnostic artifacts for failed runs into a human-readable directory
/// under `<state_dir>/diagnostics/` and immediately remove the ephemeral
/// `<state_dir>/work/<id>/` directory.
#[allow(clippy::too_many_arguments)]
pub fn finalize_work_dir(
    state_dir: &Path,
    id: &str,
    profile: Option<&str>,
    status: &str,
    preserve_diagnostics: bool,
    diagnostics_days: u32,
    now: i64,
    summary: Option<Value>,
) -> FinalizeOutcome {
    let mut outcome = FinalizeOutcome::default();
    let work_dir = work_root(state_dir, id);
    if !work_dir.exists() {
        return outcome;
    }
    if reject_reparse(&work_dir).is_err() {
        return outcome;
    }

    if preserve_diagnostics && diagnostics_days > 0 {
        let single_files: [(&[&str], &str); 4] = [
            (
                &[
                    "execution/callbacks.jsonl",
                    "work/callbacks.jsonl",
                    "callbacks.jsonl",
                ],
                "callbacks.jsonl",
            ),
            (
                &[
                    "execution/debug/asst.log",
                    "work/debug/asst.log",
                    "debug/asst.log",
                ],
                "asst.log",
            ),
            (&["worker/worker.log", "worker.log"], "worker.log"),
            (
                &["execution/business-outcome.json", "business-outcome.json"],
                "business-outcome.json",
            ),
        ];
        let mut found_files: Vec<(PathBuf, &str)> = Vec::new();
        for (candidates, target_name) in single_files {
            for rel in candidates {
                let candidate = work_dir.join(rel);
                if candidate.is_file() && reject_reparse(&candidate).is_ok() {
                    found_files.push((candidate, target_name));
                    break;
                }
            }
        }
        let mut screenshots = Vec::new();
        for rel in ["execution/debug", "work/debug", "debug"] {
            collect_screenshots(&work_dir.join(rel), &mut screenshots);
        }

        if !found_files.is_empty() || !screenshots.is_empty() || summary.is_some() {
            let stamp = format_shanghai_stamp(now);
            let prof = safe_segment(profile.unwrap_or("daemon"), "daemon");
            let st = safe_segment(status, "failed");
            let short_id = safe_segment(&id.chars().take(8).collect::<String>(), "run");
            let base = state_dir.join(DIAGNOSTICS_DIR);
            let mut dest = base.join(format!("{stamp}_{prof}_{st}_{short_id}"));
            if dest.exists() {
                dest = base.join(format!("{stamp}_{prof}_{st}_{}", safe_segment(id, "run")));
            }
            if fs::create_dir_all(&dest).is_ok() {
                for (src, target_name) in found_files {
                    let dst = dest.join(target_name);
                    if move_or_copy(&src, &dst).is_ok() && target_name == "callbacks.jsonl" {
                        outcome
                            .callback_logs
                            .push(dst.to_string_lossy().into_owned());
                    }
                }
                if !screenshots.is_empty() {
                    let shots_dir = dest.join("screenshots");
                    for (idx, src) in screenshots.into_iter().enumerate() {
                        let name = src
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(|n| format!("{idx:02}_{n}"))
                            .unwrap_or_else(|| format!("{idx:02}.png"));
                        let _ = move_or_copy(&src, &shots_dir.join(name));
                    }
                }
                if let Some(summary) = summary
                    && let Ok(bytes) = serde_json::to_vec_pretty(&summary)
                {
                    let _ = fs::write(dest.join("summary.json"), bytes);
                }
                outcome.diagnostic_dir = Some(dest);
            }
        }
    }

    remove_dir_safe(&work_dir);
    outcome
}

/// Update the `account.history` entry for `attempt_id` so its `callbackLogs`
/// references point at archived `diagnostics/` files (or empty when cleaned).
pub fn update_history_callback_logs(
    store: &mut Store,
    profile: &str,
    attempt_id: &str,
    archived_logs: &[String],
) {
    let Ok(Some(fact)) = store.fact("account.history", profile) else {
        return;
    };
    let Some(mut entries) = fact.value.as_array().cloned() else {
        return;
    };
    let mut updated = false;
    for entry in &mut entries {
        if entry["attemptId"].as_str() == Some(attempt_id) {
            entry["callbackLogs"] = serde_json::json!(archived_logs);
            updated = true;
            break;
        }
    }
    if updated {
        let _ = store.put_fact(
            "account.history",
            profile,
            Some(fact.version),
            Value::Array(entries),
        );
    }
}

fn entry_mtime_secs(path: &Path) -> Option<i64> {
    let modified = fs::symlink_metadata(path).ok()?.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_secs()).ok()
}

fn sweep_ephemeral_dir(root: &Path, active: &BTreeSet<String>) -> crate::Result<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    reject_reparse(root)?;
    let mut removed = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str() else { continue };
        if active.contains(id) {
            continue;
        }
        let path = entry.path();
        if reject_reparse(&path).is_err() {
            continue;
        }
        if path.is_dir() {
            fs::remove_dir_all(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn parse_shanghai_stamp(name: &str) -> Option<i64> {
    let prefix = name.get(..17)?;
    let naive = chrono::NaiveDateTime::parse_from_str(prefix, "%Y-%m-%d_%H%M%S").ok()?;
    let offset = FixedOffset::east_opt(8 * 3600)?;
    Some(naive.and_local_timezone(offset).single()?.timestamp())
}

fn sweep_diagnostics_dir(root: &Path, diagnostics_days: u32, now: i64) -> crate::Result<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    reject_reparse(root)?;
    let cutoff = now.saturating_sub(i64::from(diagnostics_days) * 86_400);
    let mut removed = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        if reject_reparse(&path).is_err() || !path.is_dir() {
            continue;
        }
        let stamp = entry
            .file_name()
            .to_str()
            .and_then(parse_shanghai_stamp)
            .or_else(|| entry_mtime_secs(&path));
        let expired = if diagnostics_days == 0 {
            true
        } else {
            stamp.is_some_and(|ts| ts < cutoff)
        };
        if expired {
            fs::remove_dir_all(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn daily_input_bucket(path: &Path) -> Option<String> {
    let mut components = path.components();
    while let Some(comp) = components.next() {
        if comp.as_os_str() == DAILY_INPUTS_DIR {
            return components
                .next()
                .and_then(|next| next.as_os_str().to_str())
                .map(str::to_owned);
        }
    }
    None
}

fn sweep_daily_inputs_dir(
    root: &Path,
    active: &BTreeSet<String>,
    now: i64,
) -> crate::Result<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    reject_reparse(root)?;
    let cutoff = now.saturating_sub(86_400);
    let mut removed = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str() else { continue };
        if active.contains(id) {
            continue;
        }
        let path = entry.path();
        if reject_reparse(&path).is_err() || !path.is_dir() {
            continue;
        }
        if entry_mtime_secs(&path).is_some_and(|ts| ts < cutoff) {
            fs::remove_dir_all(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Collect every operation/attempt ID that must remain protected on disk.
pub fn collect_active_ids(
    store: &Store,
    extra: &BTreeSet<String>,
) -> crate::Result<BTreeSet<String>> {
    let mut active = extra.clone();
    for op in store.current()? {
        active.insert(op.id);
    }
    for row in crate::daily::active_rows(store)? {
        if !row.phase.terminal() {
            active.insert(row.id);
            if let Some(op_id) = row.operation_id {
                active.insert(op_id);
            }
            for attempt in row.attempts {
                active.insert(attempt.id);
            }
            for file in row.definition.files {
                if let Some(bucket) = daily_input_bucket(&file.path) {
                    active.insert(bucket);
                }
            }
        }
    }
    Ok(active)
}

/// Sweep orphaned `work/` sandboxes, expired `diagnostics/` folders, stale
/// `daily-inputs/` buckets, and legacy pre-refactor `operations/` folders on a
/// background maintenance thread without holding the actor loop.
pub fn sweep_disk(
    workspace: &Path,
    cleanup: &Cleanup,
    active: &BTreeSet<String>,
    now: i64,
) -> crate::Result<DiskSweepReport> {
    let work_removed = sweep_ephemeral_dir(&workspace.join(WORK_DIR), active)?;
    let diagnostics_removed = sweep_diagnostics_dir(
        &workspace.join(DIAGNOSTICS_DIR),
        cleanup.diagnostics_days,
        now,
    )?;
    let daily_inputs_removed =
        sweep_daily_inputs_dir(&workspace.join(DAILY_INPUTS_DIR), active, now)?;
    let legacy_dir = workspace.join(LEGACY_OPERATIONS_DIR);
    let legacy_operations_removed = sweep_ephemeral_dir(&legacy_dir, active)?;
    if legacy_dir.is_dir() && fs::read_dir(&legacy_dir)?.next().is_none() {
        let _ = fs::remove_dir(&legacy_dir);
    }
    Ok(DiskSweepReport {
        work_removed,
        diagnostics_removed,
        daily_inputs_removed,
        legacy_operations_removed,
    })
}

/// Sweep SQLite state (expired activities, logs, events, old archived operations,
/// bloated legacy payloads + VACUUM), orphaned `work/` sandboxes, expired
/// `diagnostics/` folders, stale `daily-inputs/` buckets, and legacy
/// pre-refactor `operations/` folders.
#[cfg(test)]
pub fn sweep(
    workspace: &Path,
    store: &mut Store,
    cleanup: &Cleanup,
    active_ids: &BTreeSet<String>,
    now: i64,
) -> crate::Result<SweepReport> {
    let active = collect_active_ids(store, active_ids)?;
    let database = store.cleanup(
        now,
        planner_core::state::CleanupPolicy::from_config(cleanup),
    )?;
    let disk = sweep_disk(workspace, cleanup, &active, now)?;

    Ok(SweepReport {
        work_removed: disk.work_removed,
        diagnostics_removed: disk.diagnostics_removed,
        daily_inputs_removed: disk.daily_inputs_removed,
        legacy_operations_removed: disk.legacy_operations_removed,
        database,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finalize_deletes_work_on_success_and_archives_readable_diagnostics_on_failure() {
        let root = tempfile::tempdir().unwrap();
        let now = 1_796_520_000i64; // 2026-12-06 09:20:00 UTC+8

        // 1. Succeeded run -> work dir removed immediately, no diagnostics dir created.
        let ok_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let ok_work = work_root(root.path(), ok_id);
        fs::create_dir_all(ok_work.join("execution/debug")).unwrap();
        fs::write(ok_work.join("execution/callbacks.jsonl"), "{}\n").unwrap();
        fs::write(ok_work.join("execution/debug/asst.log"), "ok").unwrap();
        let ok_out = finalize_work_dir(
            root.path(),
            ok_id,
            Some("beta"),
            "succeeded",
            false,
            7,
            now,
            None,
        );
        assert!(!ok_work.exists());
        assert!(ok_out.diagnostic_dir.is_none());
        assert!(ok_out.callback_logs.is_empty());

        // 2. Failed run -> diagnostics archived in readable folder, work dir deleted.
        let fail_id = "1234567890abcdef1234567890abcdef";
        let fail_work = work_root(root.path(), fail_id);
        fs::create_dir_all(fail_work.join("execution/debug/map")).unwrap();
        fs::create_dir_all(fail_work.join("worker")).unwrap();
        fs::write(fail_work.join("execution/callbacks.jsonl"), "{\"m\":1}\n").unwrap();
        fs::write(fail_work.join("execution/debug/asst.log"), "asst log").unwrap();
        fs::write(fail_work.join("execution/debug/map/shot.jpeg"), "img").unwrap();
        fs::write(fail_work.join("worker/worker.log"), "worker log").unwrap();
        fs::write(fail_work.join("daily-plan.json"), "transient").unwrap();

        let fail_out = finalize_work_dir(
            root.path(),
            fail_id,
            Some("beta"),
            "failed",
            true,
            7,
            now,
            Some(json!({"reason": "boom"})),
        );
        assert!(!fail_work.exists());
        let diag = fail_out.diagnostic_dir.expect("diagnostic dir created");
        let dir_name = diag.file_name().unwrap().to_str().unwrap();
        assert!(dir_name.contains("_beta_failed_12345678"), "got {dir_name}");
        assert!(diag.join("callbacks.jsonl").is_file());
        assert!(diag.join("asst.log").is_file());
        assert!(diag.join("worker.log").is_file());
        assert!(diag.join("summary.json").is_file());
        assert!(diag.join("screenshots/00_shot.jpeg").is_file());
        assert!(!diag.join("daily-plan.json").exists());
        assert_eq!(fail_out.callback_logs.len(), 1);
    }

    #[test]
    fn sweep_removes_orphan_work_legacy_operations_and_expired_diagnostics() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(&root.path().join("state")).unwrap();
        let now = 2_000_000_000i64;

        fs::create_dir_all(root.path().join("work/active-id")).unwrap();
        fs::create_dir_all(root.path().join("work/orphan-id")).unwrap();
        fs::create_dir_all(root.path().join("daily-inputs/active-id")).unwrap();
        fs::create_dir_all(root.path().join("daily-inputs/stale-input")).unwrap();
        fs::create_dir_all(root.path().join("operations/legacy-id")).unwrap();
        let old_diag = root
            .path()
            .join("diagnostics/2026-01-01_000000_beta_failed_old");
        let fresh_name = format!("{}_beta_failed_fresh", format_shanghai_stamp(now - 3600));
        let fresh_diag = root.path().join("diagnostics").join(fresh_name);
        fs::create_dir_all(&old_diag).unwrap();
        fs::create_dir_all(&fresh_diag).unwrap();

        let mut active = BTreeSet::new();
        active.insert("active-id".into());
        let report = sweep(root.path(), &mut store, &Cleanup::default(), &active, now).unwrap();

        assert_eq!(report.work_removed, 1);
        assert_eq!(report.daily_inputs_removed, 1);
        assert_eq!(report.legacy_operations_removed, 1);
        assert_eq!(report.diagnostics_removed, 1);
        assert!(root.path().join("work/active-id").is_dir());
        assert!(!root.path().join("work/orphan-id").exists());
        assert!(root.path().join("daily-inputs/active-id").is_dir());
        assert!(!root.path().join("daily-inputs/stale-input").exists());
        assert!(!root.path().join("operations").exists());
        assert!(!old_diag.exists());
        assert!(fresh_diag.is_dir());
        assert_eq!(
            daily_input_bucket(Path::new("/tmp/state/daily-inputs/queue-abc/0/0.data")).as_deref(),
            Some("queue-abc")
        );
    }
}
