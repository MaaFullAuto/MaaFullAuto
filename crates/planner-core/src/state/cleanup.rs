//! Retention cleanup and SQLite compaction for logs, events, archived operations,
//! and expired short-term activity facts.
use super::*;
use rusqlite::params;
use std::collections::BTreeSet;

pub const DEFAULT_MAX_EVENTS: usize = 1000;

const ACTIVITY_NAMESPACES: [&str; 7] = [
    "ledger.stage",
    "ledger.reopen",
    "ledger.shop",
    "ledger.reward",
    "ledger.navigation",
    "ledger.roi",
    "activity.lifetime",
];

const OPERATION_FACT_NAMESPACES: [&str; 6] = [
    "operation.clock",
    "worker",
    "execution",
    "ledger.attempt",
    "history.dependency",
    "maintenance.operation",
];

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CleanupPolicy {
    pub log_days: u32,
    pub history_days: u32,
    pub max_events: usize,
}

impl CleanupPolicy {
    pub fn from_config(cleanup: &crate::config::Cleanup) -> Self {
        Self {
            log_days: cleanup.log_days,
            history_days: cleanup.history_days,
            max_events: DEFAULT_MAX_EVENTS,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupReport {
    pub logs_deleted: usize,
    pub events_deleted: usize,
    pub operations_deleted: usize,
    pub operations_compacted: usize,
    pub facts_deleted: usize,
    pub expired_activities: Vec<String>,
    pub vacuumed: bool,
}

impl Store {
    /// Remove expired logs, excess/old events, expired archived operations, and
    /// short-term activity facts whose lifetime has ended; compact any legacy
    /// bloated operation payloads and shrink the SQLite database file.
    pub fn cleanup(&mut self, now: i64, policy: CleanupPolicy) -> Result<CleanupReport> {
        let log_cutoff = now.saturating_sub(i64::from(policy.log_days) * 86_400);
        let history_cutoff = now.saturating_sub(i64::from(policy.history_days) * 86_400);
        let max_events = i64::try_from(policy.max_events.max(1)).unwrap_or(1000);

        let mut report = self.write(|tx| {
            let mut report = CleanupReport::default();

            // 1. Delete expired short-term activity facts.
            let expired_activities = collect_expired_activities(tx, now)?;
            report.expired_activities = expired_activities.iter().cloned().collect();
            report.facts_deleted += delete_expired_activity_facts(tx, &expired_activities, now)?;

            // 2. Delete logs older than log_days.
            report.logs_deleted = tx.execute(
                "DELETE FROM logs WHERE timestamp_seconds IS NOT NULL AND timestamp_seconds < ?1",
                [log_cutoff],
            )?;

            // 3. Cap events to max_events newest rows, and drop events whose payload `at` < log_cutoff.
            report.events_deleted += tx.execute(
                "DELETE FROM events WHERE sequence NOT IN (
                    SELECT sequence FROM events ORDER BY sequence DESC LIMIT ?1
                )",
                [max_events],
            )?;
            let old_event_seqs = {
                let mut stmt = tx.prepare("SELECT sequence, payload FROM events")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?;
                let mut expired = Vec::new();
                for row in rows {
                    let (seq, payload) = row?;
                    if let Ok(value) = serde_json::from_str::<Value>(&payload) {
                        let ts = value
                            .get("at")
                            .and_then(Value::as_i64)
                            .or_else(|| value.get("finished_at").and_then(Value::as_i64))
                            .or_else(|| value.get("created_at").and_then(Value::as_i64));
                        if ts.is_some_and(|t| t < log_cutoff) {
                            expired.push(seq);
                        }
                    }
                }
                expired
            };
            for seq in old_event_seqs {
                report.events_deleted +=
                    tx.execute("DELETE FROM events WHERE sequence = ?1", [seq])?;
            }

            // 4. Identify protected operations (unarchived, active daily occurrences/followups, latest login).
            let protected = collect_protected_operations(tx)?;
            let clocks = load_operation_clocks(tx)?;

            let archived_rows = {
                let mut stmt =
                    tx.prepare("SELECT id, payload FROM operations WHERE archived = 1")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                rows.collect::<rusqlite::Result<Vec<_>>>()?
            };

            let mut deleted_ops = BTreeSet::new();
            for (id, raw_payload) in archived_rows {
                let Ok(mut payload) = serde_json::from_str::<Value>(&raw_payload) else {
                    continue;
                };
                let finished_at = clocks.get(&id).copied().or_else(|| {
                    payload
                        .pointer("/result/finished_at")
                        .and_then(Value::as_i64)
                        .or_else(|| {
                            payload
                                .pointer("/result/occurrence/finished_at")
                                .and_then(Value::as_i64)
                        })
                        .or_else(|| {
                            payload
                                .pointer("/result/daily_archive/finished_at")
                                .and_then(Value::as_i64)
                        })
                });
                if !protected.contains(&id) && finished_at.is_some_and(|ts| ts < history_cutoff) {
                    deleted_ops.insert(id);
                    continue;
                }
                if compact_operation_payload(&mut payload) {
                    let encoded = serde_json::to_string(&payload)?;
                    tx.execute(
                        "UPDATE operations SET payload = ?2 WHERE id = ?1",
                        params![id, encoded],
                    )?;
                    report.operations_compacted += 1;
                }
            }

            for id in &deleted_ops {
                report.operations_deleted +=
                    tx.execute("DELETE FROM operations WHERE id = ?1", [id])?;
                for namespace in OPERATION_FACT_NAMESPACES {
                    report.facts_deleted += tx.execute(
                        "DELETE FROM facts WHERE namespace = ?1 AND key = ?2",
                        params![namespace, id],
                    )?;
                }
            }

            // 5. Prune expired daily.history and ledger.processed facts.
            report.facts_deleted += delete_expired_history_facts(tx, &deleted_ops, history_cutoff)?;

            Ok(report)
        })?;

        if report.logs_deleted > 0
            || report.events_deleted > 0
            || report.operations_deleted > 0
            || report.operations_compacted > 0
            || report.facts_deleted > 0
        {
            self.db
                .execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
            report.vacuumed = true;
        }
        Ok(report)
    }
}

fn collect_expired_activities(tx: &Transaction<'_>, now: i64) -> Result<BTreeSet<String>> {
    let mut stmt =
        tx.prepare("SELECT key, value FROM facts WHERE namespace = 'activity.lifetime'")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut expired = BTreeSet::new();
    for row in rows {
        let (key, raw) = row?;
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        if value["ends_at"].as_i64().is_some_and(|ends| ends < now) {
            let id = value["activity_id"].as_str().unwrap_or(&key);
            expired.insert(id.to_owned());
        }
    }
    Ok(expired)
}

fn delete_expired_activity_facts(
    tx: &Transaction<'_>,
    expired: &BTreeSet<String>,
    now: i64,
) -> Result<usize> {
    let mut to_delete = Vec::new();
    let mut stmt = tx.prepare("SELECT key, value FROM facts WHERE namespace = ?1")?;
    for namespace in ACTIVITY_NAMESPACES {
        let rows = stmt.query_map([namespace], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (key, raw) = row?;
            let Ok(value) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let activity_id = value["activity_id"]
                .as_str()
                .or_else(|| (namespace == "activity.lifetime").then_some(key.as_str()));
            let is_expired_activity = activity_id.is_some_and(|id| expired.contains(id));
            let is_expired_reopen = namespace == "ledger.reopen"
                && value["available_until"]
                    .as_i64()
                    .is_some_and(|until| until < now);
            if is_expired_activity || is_expired_reopen {
                to_delete.push((namespace, key));
            }
        }
    }
    drop(stmt);
    let mut deleted = 0;
    for (namespace, key) in to_delete {
        deleted += tx.execute(
            "DELETE FROM facts WHERE namespace = ?1 AND key = ?2",
            params![namespace, key],
        )?;
    }
    Ok(deleted)
}

fn collect_protected_operations(tx: &Transaction<'_>) -> Result<BTreeSet<String>> {
    let mut protected = BTreeSet::new();
    {
        let mut stmt = tx.prepare("SELECT id FROM operations WHERE archived = 0")?;
        for row in stmt.query_map([], |row| row.get::<_, String>(0))? {
            protected.insert(row?);
        }
    }
    {
        let mut stmt = tx.prepare(
            "SELECT namespace, value FROM facts WHERE namespace IN ('daily.occurrence', 'daily.followup', 'account.login')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (namespace, raw) = row?;
            let Ok(value) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            match namespace.as_str() {
                "daily.occurrence" => {
                    if let Some(id) = value["operation_id"].as_str() {
                        protected.insert(id.to_owned());
                    }
                    for attempt in value["attempts"].as_array().into_iter().flatten() {
                        if let Some(id) = attempt["id"].as_str() {
                            protected.insert(id.to_owned());
                        }
                    }
                }
                "daily.followup" => {
                    if let Some(id) = value.pointer("/after/operation_id").and_then(Value::as_str) {
                        protected.insert(id.to_owned());
                    }
                }
                "account.login" => {
                    if let Some(id) = value["attemptId"].as_str() {
                        protected.insert(id.to_owned());
                    }
                }
                _ => {}
            }
        }
    }
    Ok(protected)
}

fn load_operation_clocks(tx: &Transaction<'_>) -> Result<BTreeMap<String, i64>> {
    let mut stmt =
        tx.prepare("SELECT key, value FROM facts WHERE namespace = 'operation.clock'")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut clocks = BTreeMap::new();
    for row in rows {
        let (key, raw) = row?;
        let Ok(value) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let ts = value["finished_at"]
            .as_i64()
            .or_else(|| value["updated_at"].as_i64())
            .or_else(|| value["created_at"].as_i64());
        if let Some(ts) = ts {
            clocks.insert(key, ts);
        }
    }
    Ok(clocks)
}

fn delete_expired_history_facts(
    tx: &Transaction<'_>,
    deleted_ops: &BTreeSet<String>,
    history_cutoff: i64,
) -> Result<usize> {
    let mut to_delete = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT namespace, key, value FROM facts WHERE namespace IN ('daily.history', 'ledger.processed')",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (namespace, key, raw) = row?;
            let Ok(value) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let expired = match namespace.as_str() {
                "daily.history" => {
                    value["operation_id"]
                        .as_str()
                        .is_some_and(|id| deleted_ops.contains(id))
                        || value["finished_at"]
                            .as_i64()
                            .is_some_and(|ts| ts < history_cutoff)
                }
                "ledger.processed" => value["attempt_id"]
                    .as_str()
                    .is_some_and(|id| deleted_ops.contains(id)),
                _ => false,
            };
            if expired {
                to_delete.push((namespace, key));
            }
        }
    }
    let mut deleted = 0;
    for (namespace, key) in to_delete {
        deleted += tx.execute(
            "DELETE FROM facts WHERE namespace = ?1 AND key = ?2",
            params![namespace, key],
        )?;
    }
    Ok(deleted)
}

/// Strip heavy runtime-only preparation blobs (`executor_request`, `spec`) from
/// archived operation payloads so historical records remain compact.
pub fn compact_prepared_value(prepared: &mut Value) -> bool {
    let Some(obj) = prepared.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for heavy in ["executor_request", "spec"] {
        if obj.remove(heavy).is_some() {
            changed = true;
        }
    }
    changed
}

fn compact_evidence_arrays(value: &mut Value) -> bool {
    const MAX_EVIDENCE: usize = 8;
    let mut changed = false;
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "evidence"
                    && let Some(arr) = v.as_array_mut()
                    && arr.len() > MAX_EVIDENCE
                {
                    let omitted = arr.len() - 7;
                    let is_string = arr.first().is_some_and(Value::is_string);
                    let tail: Vec<Value> = arr.drain(arr.len() - 5..).collect();
                    arr.truncate(2);
                    if is_string {
                        arr.push(Value::String(format!("...({omitted} omitted)")));
                    } else {
                        arr.push(serde_json::json!({"omitted": omitted}));
                    }
                    arr.extend(tail);
                    changed = true;
                    continue;
                }
                changed |= compact_evidence_arrays(v);
            }
        }
        Value::Array(items) => {
            for item in items {
                changed |= compact_evidence_arrays(item);
            }
        }
        _ => {}
    }
    changed
}

fn compact_operation_payload(payload: &mut Value) -> bool {
    let mut changed = false;
    if let Some(prepared) = payload.pointer_mut("/result/prepared") {
        changed |= compact_prepared_value(prepared);
    }
    if let Some(result) = payload.get_mut("result") {
        changed |= compact_evidence_arrays(result);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::logs::LogRecord;
    use serde_json::json;

    #[test]
    fn cleanup_prunes_expired_activities_logs_events_and_operations_while_protecting_active() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path()).unwrap();
        let now = 2_000_000_000i64;
        let old = now - 20 * 86_400;
        let recent = now - 2 * 86_400;

        // Expired and active short-term activities.
        store
            .put_fact(
                "activity.lifetime",
                "act_old",
                None,
                json!({"activity_id":"act_old","starts_at":old - 86400,"ends_at":old}),
            )
            .unwrap();
        store
            .put_fact(
                "ledger.stage",
                "k1",
                None,
                json!({"profile":"beta","activity_id":"act_old","stage_id":"s1"}),
            )
            .unwrap();
        store
            .put_fact(
                "ledger.shop",
                "k2",
                None,
                json!({"profile":"beta","activity_id":"act_old"}),
            )
            .unwrap();
        store
            .put_fact(
                "ledger.reopen",
                "k3",
                None,
                json!({"profile":"beta","activity_id":"act_reopen_expired","available_until":old}),
            )
            .unwrap();
        store
            .put_fact(
                "activity.lifetime",
                "act_live",
                None,
                json!({"activity_id":"act_live","starts_at":recent,"ends_at":now + 86400}),
            )
            .unwrap();
        store
            .put_fact(
                "ledger.stage",
                "k_live",
                None,
                json!({"profile":"beta","activity_id":"act_live","stage_id":"s8"}),
            )
            .unwrap();

        // Old and recent logs.
        let old_ts = chrono::DateTime::from_timestamp(old, 0)
            .unwrap()
            .to_rfc3339();
        let recent_ts = chrono::DateTime::from_timestamp(recent, 0)
            .unwrap()
            .to_rfc3339();
        store
            .append_log(&LogRecord {
                timestamp: old_ts,
                level: "info".into(),
                channel: "daemon".into(),
                message: "old log".into(),
                stage: Some("test".into()),
            })
            .unwrap();
        store
            .append_log(&LogRecord {
                timestamp: recent_ts,
                level: "info".into(),
                channel: "daemon".into(),
                message: "recent log".into(),
                stage: Some("test".into()),
            })
            .unwrap();

        // Archived old op, archived recent bloated op, and active op.
        let req = |key: &str| Request {
            action: "daily.attempt".into(),
            profile: Some("beta".into()),
            idempotency_key: key.into(),
            config_revision: "rev".into(),
            params: json!({}),
            latest_start_at: None,
        };
        store.admit("op-old", req("k-old"), old).unwrap();
        store
            .finish_at("op-old", Status::Succeeded, Some(json!({})), None, old)
            .unwrap();

        store.admit("op-recent", req("k-recent"), recent).unwrap();
        store
            .finish_at(
                "op-recent",
                Status::Succeeded,
                Some(json!({
                    "prepared": {
                        "profile": "beta",
                        "executor_request": {"huge": "blob"},
                        "spec": {"huge": "blob"}
                    }
                })),
                None,
                recent,
            )
            .unwrap();

        store.admit("op-active", req("k-active"), old).unwrap();

        // Events beyond cap.
        for i in 0..5 {
            store
                .commit_control(&[], &[], &[("daily", json!({"n": i, "at": recent}))])
                .unwrap();
        }

        let report = store
            .cleanup(
                now,
                CleanupPolicy {
                    log_days: 7,
                    history_days: 14,
                    max_events: 3,
                },
            )
            .unwrap();

        assert_eq!(report.expired_activities, vec!["act_old"]);
        assert_eq!(report.logs_deleted, 1);
        assert_eq!(report.events_deleted, 4); // 2 from finish_at + 5 explicit, cap=3 => 4 deleted
        assert_eq!(report.operations_deleted, 1);
        assert_eq!(report.operations_compacted, 1);
        assert!(report.vacuumed);

        assert!(
            store
                .fact("activity.lifetime", "act_old")
                .unwrap()
                .is_none()
        );
        assert!(store.fact("ledger.stage", "k1").unwrap().is_none());
        assert!(store.fact("ledger.shop", "k2").unwrap().is_none());
        assert!(store.fact("ledger.reopen", "k3").unwrap().is_none());
        assert!(
            store
                .fact("activity.lifetime", "act_live")
                .unwrap()
                .is_some()
        );
        assert!(store.fact("ledger.stage", "k_live").unwrap().is_some());

        assert!(store.get("op-old").unwrap().is_none());
        assert!(store.get("op-active").unwrap().is_some());
        let compacted = store.get("op-recent").unwrap().unwrap();
        let prep = &compacted.result.unwrap()["prepared"];
        assert_eq!(prep["profile"], "beta");
        assert!(prep.get("executor_request").is_none());
        assert!(prep.get("spec").is_none());
    }
}
