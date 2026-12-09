//! Bounded credential-free account projections. Never infer login from process starts.
use crate::protocol::{ApiError, Code, Reply};
use planner_core::state::Store;
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    profile: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "limit")]
    limit: usize,
}
fn limit() -> usize {
    50
}
pub fn query(store: &Store, method: &str, params: Value, root: &std::path::Path) -> Reply {
    let p: Params = crate::protocol::parse(params)?;
    if p.profile.is_empty() || p.limit == 0 || p.limit > 100 || p.offset > 100000 {
        return Err(ApiError::new(
            Code::InvalidRequest,
            "account page out of range",
        ));
    }
    if method == "account.overview" {
        return overview(store, &p.profile);
    }
    let rows = store
        .fact("account.history", &p.profile)?
        .and_then(|f| f.value.as_array().cloned())
        .unwrap_or_default();
    let total = rows.len();
    let page = rows
        .into_iter()
        .skip(p.offset)
        .take(p.limit)
        .collect::<Vec<_>>();
    let history=page.iter().map(|v|json!({"time":v["finishedAt"].as_i64().and_then(|t|chrono::DateTime::from_timestamp(t,0)).map(|t|t.to_rfc3339()),"result":v["result"],"detail":format!("attempt {} · {} businesses · {} verified facts",v["attemptId"].as_str().unwrap_or(""),v["businessCount"],v["evidenceCount"])})).collect::<Vec<_>>();
    let logs = read_logs(root, &page);
    Ok(
        json!({"history":history,"logs":logs,"nextOffset":if p.offset+page.len()<total {Some(p.offset+page.len())}else{None},"indexedRecords":total,"retentionLimit":200,"logFiles":log_files(root,&page)}),
    )
}

pub(super) fn overview(store: &Store, profile: &str) -> Reply {
    let login = store
        .fact("account.login", profile)?
        .map_or(Value::Null, |fact| fact.value);
    let runs = crate::daily::account_runs(store, profile)
        .map_err(|_| ApiError::new(Code::InternalError, "daily status unavailable"))?;
    Ok(json!({
        "lastLogin": login["observedAt"], "lastResult": login["result"],
        "attemptId": login["attemptId"], "runs": runs,
    }))
}

fn allowed_log_roots(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    [
        crate::retention::DIAGNOSTICS_DIR,
        crate::retention::WORK_DIR,
    ]
    .into_iter()
    .filter_map(|sub| root.join(sub).canonicalize().ok())
    .collect()
}

// Export numeric callback observations and known task chain names only. Raw callback
// payloads can contain account/device data and are never returned through the GUI.
fn read_logs(root: &std::path::Path, page: &[Value]) -> Vec<String> {
    use std::io::{BufRead, Read};
    let roots = allowed_log_roots(root);
    if roots.is_empty() {
        return vec![];
    }
    let mut logs = vec![];
    for row in page.iter().take(5) {
        for path in row["callbackLogs"].as_array().into_iter().flatten().take(8) {
            let Some(path) = path.as_str() else { continue };
            let path = std::path::Path::new(path);
            if planner_runtime::cache::reject_reparse(path).is_err() {
                continue;
            }
            let Ok(path) = path.canonicalize() else {
                continue;
            };
            if !roots.iter().any(|allowed| path.starts_with(allowed)) {
                continue;
            }
            let Ok(file) = std::fs::File::open(path) else {
                continue;
            };
            for line in std::io::BufReader::new(file.take(1024 * 1024))
                .split(b'\n')
                .take(10000)
            {
                let Ok(line) = line else { break };
                let Ok(event) =
                    serde_json::from_slice::<planner_runtime::core::CallbackEvent>(&line)
                else {
                    continue;
                };
                let chain = event.payload["taskchain"]
                    .as_str()
                    .filter(|s| {
                        matches!(
                            *s,
                            "StartUp"
                                | "Fight"
                                | "Recruit"
                                | "Infrast"
                                | "Mall"
                                | "Award"
                                | "CloseDown"
                                | "Copilot"
                        )
                    })
                    .unwrap_or("other");
                logs.push(format!(
                    "{} attempt={} callback={} chain={} task={}",
                    event.received_at_ms,
                    row["attemptId"].as_str().unwrap_or(""),
                    message_name(event.message),
                    chain,
                    event.payload["taskid"].as_i64().unwrap_or(-1)
                ));
                if logs.len() >= 200 {
                    return logs;
                }
            }
        }
    }
    logs
}

fn message_name(message: i32) -> String {
    match message {
        0 => "InternalError",
        1 => "InitializationFailed",
        2 => "ConnectionInfo",
        3 => "AllTasksCompleted",
        10000 => "TaskChainError",
        10001 => "TaskChainStart",
        10002 => "TaskChainCompleted",
        10003 => "TaskChainExtraInfo",
        10004 => "TaskChainStopped",
        20000 => "SubTaskError",
        20001 => "SubTaskStart",
        20002 => "SubTaskCompleted",
        20003 => "SubTaskExtraInfo",
        _ => return format!("Callback({message})"),
    }
    .into()
}

fn log_files(root: &std::path::Path, page: &[Value]) -> Vec<String> {
    let roots = allowed_log_roots(root);
    if roots.is_empty() {
        return vec![];
    }
    let mut files = vec![];
    for row in page.iter().take(5) {
        for value in row["callbackLogs"].as_array().into_iter().flatten().take(8) {
            let Some(path) = value.as_str() else { continue };
            let path = std::path::Path::new(path);
            if planner_runtime::cache::reject_reparse(path).is_err() {
                continue;
            }
            if let Ok(path) = path.canonicalize()
                && roots.iter().any(|allowed| path.starts_with(allowed))
                && path.is_file()
            {
                let name = path.to_string_lossy().into_owned();
                if !files.contains(&name) {
                    files.push(name);
                }
            }
        }
    }
    files
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use planner_execution::{ExecutionOutcome, ExecutionStatus};
    #[test]
    fn recent_history_is_bounded_paged_and_cannot_leak_raw_payload_or_outside_paths() {
        let root = tempfile::tempdir().unwrap();
        let diagnostics = root
            .path()
            .join("diagnostics/2026-12-06_090000_a_failed_attempt");
        std::fs::create_dir_all(&diagnostics).unwrap();
        let log = diagnostics.join("callbacks.jsonl");
        let outside = root.path().join("outside.jsonl");
        let payload = "{\"message\":10001,\"received_at_ms\":123,\"payload\":{\"taskchain\":\"StartUp\",\"token\":\"SECRET\",\"password\":\"SECRET\"}}\n";
        std::fs::write(&log, payload).unwrap();
        std::fs::write(&outside, payload).unwrap();
        let mut store = Store::open(&root.path().join("state")).unwrap();
        for i in 0..205 {
            let id = format!("attempt-{i}");
            let outcome = ExecutionOutcome {
                attempt_id: id.clone(),
                status: ExecutionStatus::Failed,
                businesses: vec![],
                ledger: vec![],
                callback_logs: vec![
                    log.to_string_lossy().into_owned(),
                    outside.to_string_lossy().into_owned(),
                ],
                interrupted_businesses: vec![],
                reason: None,
            };
            let changes = crate::ledger::changes(&store, "a", &id, &outcome, i).unwrap();
            store.commit_control(&changes, &[], &[]).unwrap();
        }
        assert!(
            query(
                &store,
                "account.overview",
                json!({"profile":"a"}),
                root.path()
            )
            .unwrap()["lastLogin"]
                .is_null()
        );
        let page = query(
            &store,
            "account.history",
            json!({"profile":"a","offset":195,"limit":10}),
            root.path(),
        )
        .unwrap();
        assert_eq!(page["history"].as_array().unwrap().len(), 5);
        assert_eq!(page["indexedRecords"], 200);
        assert!(page["nextOffset"].is_null());
        assert_eq!(page["logFiles"].as_array().unwrap().len(), 1);
        assert!(!page.to_string().contains("SECRET"));
        assert!(!page.to_string().contains("outside.jsonl"));
        assert!(page["logs"].to_string().contains("TaskChainStart"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planner_execution::{EvidenceRef, ExecutionOutcome, ExecutionStatus, LedgerEvent};
    #[test]
    fn morning_login_in_failed_attempt_updates_account_without_granting_exemption() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path()).unwrap();
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-15T08:00:00+08:00")
            .unwrap()
            .timestamp();
        let outcome = ExecutionOutcome {
            attempt_id: "attempt".into(),
            status: ExecutionStatus::Failed,
            businesses: vec![],
            ledger: vec![LedgerEvent::LoginSucceeded {
                business_id: "startup".into(),
                started_at_ms: (now as u64) * 1000,
                observed_at_ms: (now as u64) * 1000 + 1000,
                evidence: vec![EvidenceRef {
                    log: "callbacks.jsonl".into(),
                    line: 1,
                    observed_at_ms: (now as u64) * 1000,
                }],
            }],
            callback_logs: vec![],
            interrupted_businesses: vec![],
            reason: None,
        };
        let changes = crate::ledger::changes(&store, "a", "attempt", &outcome, now + 10).unwrap();
        store.commit_control(&changes, &[], &[]).unwrap();
        let result = query(
            &store,
            "account.overview",
            json!({"profile":"a"}),
            root.path(),
        )
        .unwrap();
        assert_eq!(result["lastLogin"], now + 1);
        assert_eq!(result["lastResult"], "failed");
        let later = ExecutionOutcome {
            attempt_id: "later".into(),
            status: ExecutionStatus::Finished,
            businesses: vec![],
            ledger: vec![],
            callback_logs: vec![],
            interrupted_businesses: vec![],
            reason: None,
        };
        let changes = crate::ledger::changes(&store, "a", "later", &later, now + 20).unwrap();
        store.commit_control(&changes, &[], &[]).unwrap();
        let current = query(
            &store,
            "account.overview",
            json!({"profile":"a"}),
            root.path(),
        )
        .unwrap();
        assert_eq!(current["attemptId"], "attempt");
        assert_eq!(current["lastResult"], "failed");

        assert!(
            store
                .fact(crate::daily::MAINTENANCE_EXEMPTION, "latest")
                .unwrap()
                .is_none()
        );
        assert!(
            query(
                &store,
                "account.overview",
                json!({"profile":"b"}),
                root.path()
            )
            .unwrap()["lastLogin"]
                .is_null()
        );
        let history = query(
            &store,
            "account.history",
            json!({"profile":"a","limit":1}),
            root.path(),
        )
        .unwrap();
        assert_eq!(history["history"].as_array().unwrap().len(), 1);
        assert!(history["logs"].as_array().unwrap().is_empty());
    }
}
