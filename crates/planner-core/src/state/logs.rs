//! Bounded presentation logs, separate from immutable execution evidence and raw callbacks.
use super::*;
pub const RETENTION: u64 = 10_000;
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LogRecord {
    pub timestamp: String,
    pub level: String,
    pub channel: String,
    pub message: String,
    pub stage: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LogEntry {
    pub sequence: u64,
    #[serde(flatten)]
    pub record: LogRecord,
}
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogPage {
    pub entries: Vec<LogEntry>,
    pub next_after: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<LogCursor>,
    pub has_more: bool,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct LogCursor {
    pub timestamp: chrono::DateTime<chrono::FixedOffset>,
    pub sequence: u64,
}
pub fn valid_channel(channel: &str) -> bool {
    channel == "daemon"
        || channel
            .strip_prefix("profile:")
            .is_some_and(|p| !p.trim().is_empty())
}
fn insert(store: &Store, record: &LogRecord) -> Result<u64> {
    if !valid_channel(&record.channel)
        || !matches!(record.level.as_str(), "info" | "warning" | "error")
        || record.message.is_empty()
        || record.message.len() > 4096
        || record.stage.as_ref().is_some_and(|s| s.len() > 128)
        || chrono::DateTime::parse_from_rfc3339(&record.timestamp).is_err()
    {
        return Err(Error::Invalid("invalid presentation log".into()));
    }
    store.write(|tx| {
        let sequence = next_sequence(tx, "logs")?;
        write_log(tx, sequence, record)?;
        prune(tx, sequence)?;
        Ok(sequence)
    })
}

pub(super) fn write_log(db: &Connection, sequence: u64, record: &LogRecord) -> Result<()> {
    let time = chrono::DateTime::parse_from_rfc3339(&record.timestamp).ok();
    // Channel is indexed separately so account edits need only update that column.
    let payload = (
        &record.timestamp,
        &record.level,
        &record.message,
        &record.stage,
    );
    db.prepare_cached(
        "INSERT OR REPLACE INTO logs (sequence, channel, timestamp_seconds, timestamp_nanos, payload)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?.execute(params![sequence, record.channel, time.map(|time| time.timestamp()),
        time.map(|time| time.timestamp_subsec_nanos()), serde_json::to_string(&payload)?])?;
    Ok(())
}

pub(super) fn prune(db: &Connection, sequence: u64) -> Result<()> {
    db.prepare_cached("DELETE FROM logs WHERE sequence <= ?1")?
        .execute([sequence.saturating_sub(RETENTION)])?;
    Ok(())
}

fn log_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LogEntry> {
    let (timestamp, level, message, stage) = json_column(row, 2)?;
    Ok(LogEntry {
        sequence: row.get(0)?,
        record: LogRecord {
            timestamp,
            level,
            channel: row.get(1)?,
            message,
            stage,
        },
    })
}

impl Store {
    pub fn log_sequence(&self) -> Result<u64> {
        Ok(self
            .db
            .prepare_cached("SELECT sequence FROM sequences WHERE stream = 'logs'")?
            .query_row([], |row| row.get(0))?)
    }

    pub fn append_log(&self, record: &LogRecord) -> Result<u64> {
        insert(self, record)
    }

    pub fn logs(&self, after: u64, limit: usize, channel: Option<&str>) -> Result<LogPage> {
        validate_page(after, limit, channel)?;
        let sql = if channel.is_some() {
            "SELECT sequence, channel, payload FROM logs WHERE sequence > ?1 AND channel = ?3
             ORDER BY sequence LIMIT ?2"
        } else {
            "SELECT sequence, channel, payload FROM logs WHERE sequence > ?1 AND ?3 IS NULL
             ORDER BY sequence LIMIT ?2"
        };
        let mut entries = self
            .db
            .prepare_cached(sql)?
            .query_map(params![after, limit + 1, channel], log_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_after = entries.last().map_or(after, |entry| entry.sequence);
        Ok(LogPage {
            entries,
            next_after,
            next_before: None,
            has_more,
        })
    }

    pub fn newest_logs(
        &self,
        before: Option<LogCursor>,
        limit: usize,
        channel: Option<&str>,
    ) -> Result<LogPage> {
        validate_page(before.map_or(0, |cursor| cursor.sequence), limit, channel)?;
        let sql = if channel.is_some() {
            "SELECT sequence, channel, payload FROM logs WHERE timestamp_seconds IS NOT NULL AND channel = ?5
                AND (timestamp_seconds, timestamp_nanos, sequence) < (?1, ?2, ?3)
             ORDER BY timestamp_seconds DESC, timestamp_nanos DESC, sequence DESC LIMIT ?4"
        } else {
            "SELECT sequence, channel, payload FROM logs WHERE timestamp_seconds IS NOT NULL AND ?5 IS NULL
                AND (timestamp_seconds, timestamp_nanos, sequence) < (?1, ?2, ?3)
             ORDER BY timestamp_seconds DESC, timestamp_nanos DESC, sequence DESC LIMIT ?4"
        };
        let (seconds, nanos, sequence) = before.map_or((i64::MAX, 0, 0), |cursor| {
            (
                cursor.timestamp.timestamp(),
                cursor.timestamp.timestamp_subsec_nanos(),
                cursor.sequence,
            )
        });
        let mut entries = self
            .db
            .prepare_cached(sql)?
            .query_map(
                params![seconds, nanos, sequence, limit + 1, channel],
                log_row,
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = entries.len() > limit;
        entries.truncate(limit);
        let next_before = entries.last().and_then(|entry| {
            Some(LogCursor {
                timestamp: chrono::DateTime::parse_from_rfc3339(&entry.record.timestamp).ok()?,
                sequence: entry.sequence,
            })
        });
        Ok(LogPage {
            entries,
            next_after: self.log_sequence()?,
            next_before,
            has_more,
        })
    }
}

fn validate_page(cursor: u64, limit: usize, channel: Option<&str>) -> Result<()> {
    if cursor > i64::MAX as u64
        || !(1..=500).contains(&limit)
        || channel.is_some_and(|channel| !valid_channel(channel))
    {
        return Err(Error::Invalid(
            "log cursor, limit or channel out of range".into(),
        ));
    }
    Ok(())
}
// Presentation uses only the action, status, and known daily result fields.
pub(super) fn project_operation(store: &Store, operation: &Operation, at: Option<i64>) {
    let action = operation.request.action.as_str();
    let daily_parent = matches!(action, "daily.run" | "daily.retry" | "daily.record");
    let outcome = operation.result.as_ref().unwrap_or(&Value::Null);
    let phase = outcome["status"].as_str();
    let fields = match operation.status {
        Status::Queued if daily_parent => match phase {
            Some("pending") if outcome["attempt_id"].is_null() => {
                ("info", "日程已排队。", "operation")
            }
            _ => return,
        },
        Status::Queued => ("info", "任务已排队。", "operation"),
        Status::Preparing if daily_parent => return,
        Status::Preparing => ("info", "正在准备任务。", "preparation"),
        Status::Running if daily_parent || matches!(action, "daily.attempt" | "execution.run") => {
            return;
        }
        Status::Running => ("info", "任务正在运行。", "execution"),
        Status::Succeeded
            if daily_parent
                && phase == Some("skipped")
                && outcome["attempts"]
                    .as_array()
                    .and_then(|rows| rows.last())
                    .is_none_or(|attempt| attempt["report_digest"].is_null()) =>
        {
            ("info", "日程已跳过。", "execution")
        }
        Status::Succeeded if daily_parent => return,
        Status::Succeeded if action == "daily.attempt" => return,
        Status::Failed | Status::Cancelled | Status::RecoveryRequired
            if action == "daily.attempt" && outcome["occurrence"].is_object() =>
        {
            return;
        }
        Status::Failed | Status::Cancelled
            if daily_parent
                && outcome["infrast_audit"]["status"] != "exhausted"
                && outcome["attempts"]
                    .as_array()
                    .and_then(|rows| rows.last())
                    .is_some_and(|attempt| {
                        let state = match operation.status {
                            Status::Failed => "failed",
                            _ => "cancelled",
                        };
                        attempt["status"] == state
                            && !attempt["report_digest"].is_null()
                            && attempt["finished_at"] == outcome["finished_at"]
                    }) =>
        {
            return;
        }
        Status::Succeeded => ("info", "任务执行完成。", "execution"),
        Status::Failed => ("error", "任务失败，请查看执行记录。", "execution"),
        Status::Cancelled => ("warning", "任务已取消。", "execution"),
        Status::RecoveryRequired => ("error", "任务结果待确认，需要恢复处理。", "execution"),
    };
    let _ = project_message(store, operation.request.profile.as_deref(), fields, at);
}

pub(super) fn project_committed(store: &Store, kind: &str, data: &Value) {
    let fields = match kind {
        "config" => {
            if data["valid"] == true {
                ("info", "后台配置已加载。", "configuration")
            } else {
                ("error", "配置无效，后台已暂停接纳新任务。", "configuration")
            }
        }
        "daemon" => ("info", "后台正在排空任务并停止或重启。", "lifecycle"),
        "alert" if data["active"] == true && data["kind"] != "daily_failed" => (
            "warning",
            "后台检测到需关注状态；请查看任务记录或服务状态。",
            "alert",
        ),
        _ => return,
    };
    let _ = project_message(store, data["profile"].as_str(), fields, None);
}

fn project_message(
    store: &Store,
    profile: Option<&str>,
    (level, message, stage): (&str, &str, &str),
    at: Option<i64>,
) -> Result<()> {
    let timestamp = at
        .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
        .unwrap_or_else(chrono::Utc::now)
        .to_rfc3339();
    insert(
        store,
        &LogRecord {
            timestamp,
            level: level.into(),
            channel: profile
                .map(|p| format!("profile:{p}"))
                .unwrap_or_else(|| "daemon".into()),
            message: message.into(),
            stage: Some(stage.into()),
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn record(channel: &str, message: &str) -> LogRecord {
        LogRecord {
            timestamp: "2026-11-16T01:17:00Z".into(),
            level: "info".into(),
            channel: channel.into(),
            message: message.into(),
            stage: Some("download".into()),
        }
    }
    #[test]
    fn awaiting_audit_updates_keep_notifications_without_queue_or_completion_noise() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path()).unwrap();
        let mut operation = store
            .admit(
                "run",
                Request {
                    action: "daily.run".into(),
                    profile: Some("fixture".into()),
                    idempotency_key: "run".into(),
                    config_revision: "revision".into(),
                    params: json!({}),
                    latest_start_at: None,
                },
                10,
            )
            .unwrap();
        for (at, status, phase) in [
            (11, Status::Preparing, "preparing"),
            (12, Status::Running, "running"),
            (13, Status::Queued, "awaiting_audit"),
            (14, Status::Queued, "awaiting_audit"),
            (15, Status::Queued, "awaiting_audit"),
            (16, Status::Succeeded, "succeeded"),
        ] {
            let expected = Some(operation.status);
            operation.status = status;
            operation.result = Some(json!({"status":phase}));
            store
                .commit_control(
                    &[],
                    &[OperationChange {
                        operation: operation.clone(),
                        expected,
                        at,
                    }],
                    &[],
                )
                .unwrap();
        }
        let mut attempt = operation.clone();
        attempt.id = "attempt".into();
        attempt.request.action = "daily.attempt".into();
        attempt.request.idempotency_key = "attempt".into();
        attempt.result =
            Some(json!({"business_verified":true,"occurrence":{"status":"awaiting_audit"}}));
        store
            .commit_control(
                &[],
                &[OperationChange {
                    operation: attempt,
                    expected: None,
                    at: 13,
                }],
                &[],
            )
            .unwrap();
        assert_eq!(store.events(0, 100).unwrap().len(), 7);
        let logs = store.logs(0, 100, Some("profile:fixture")).unwrap();
        assert!(logs.entries.is_empty());
        assert_eq!(store.get("run").unwrap().unwrap().status, Status::Succeeded);
    }
    #[test]
    fn filtered_pages_are_durable_and_never_skip_other_channels() {
        let root = tempfile::tempdir().unwrap();
        {
            let store = Store::open(root.path()).unwrap();
            for channel in ["daemon", "profile:博士", "daemon", "profile:博士"] {
                store.append_log(&record(channel, "准备中")).unwrap();
            }
        }
        let store = Store::open(root.path()).unwrap();
        let first = store.logs(0, 1, Some("profile:博士")).unwrap();
        assert!(first.has_more);
        assert_eq!(first.next_after, 2);
        let second = store
            .logs(first.next_after, 1, Some("profile:博士"))
            .unwrap();
        assert!(!second.has_more);
        assert_eq!(second.next_after, 4);
        assert_eq!(
            store.logs(4, 1, Some("profile:博士")).unwrap().next_after,
            4
        );
        assert_eq!(store.logs(0, 500, Some("daemon")).unwrap().entries.len(), 2);
        assert!(store.logs(0, 0, None).is_err());
        assert!(store.logs(0, 501, None).is_err());
        assert!(store.logs(u64::MAX, 1, None).is_err());
        assert!(store.append_log(&record("profile:", "bad")).is_err());
        assert!(store.append_log(&record("other", "bad")).is_err());
    }
    #[test]
    fn legal_long_profile_names_round_trip_without_a_channel_limit() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        let name = "博士".repeat(2000);
        let channel = format!("profile:{name}");
        store.append_log(&record(&channel, "准备中")).unwrap();
        let page = store.logs(0, 10, Some(&channel)).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].record.channel, channel);
        assert_eq!(
            store
                .logs(0, 10, Some(&format!("profile:{name}x")))
                .unwrap()
                .entries
                .len(),
            0
        );
    }
    #[test]
    fn retention_is_bounded_and_events_do_not_expose_payloads() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path()).unwrap();
        let log = record("daemon", "下载中");
        store
            .write(|tx| {
                for sequence in 1..=RETENTION {
                    write_log(tx, sequence, &log)?;
                }
                advance_sequence(tx, "logs", RETENTION)
            })
            .unwrap();
        for _ in 0..3 {
            store.append_log(&log).unwrap();
        }
        let total: u64 = store
            .db
            .query_row("SELECT count(*) FROM logs", [], |row| row.get(0))
            .unwrap();
        assert_eq!(total, RETENTION);
        let first = store.logs(0, 1, None).unwrap();
        assert_eq!(first.entries[0].sequence, 4);
        store
            .admit(
                "id",
                Request {
                    action: "execution.run".into(),
                    profile: Some("博士".into()),
                    idempotency_key: "key".into(),
                    config_revision: "revision".into(),
                    params: json!({"token":"secret"}),
                    latest_start_at: None,
                },
                10,
            )
            .unwrap();
        store
            .finish_at(
                "id",
                Status::Failed,
                Some(json!({"password":"secret"})),
                Some("secret".into()),
                11,
            )
            .unwrap();
        let page = store.logs(0, 500, Some("profile:博士")).unwrap();
        assert_eq!(page.entries.len(), 1);
        assert!(!serde_json::to_string(&page).unwrap().contains("secret"));
    }
    #[test]
    fn log_insert_trigger_failure_does_not_block_core_events_or_archive() {
        let root = tempfile::tempdir().unwrap();
        let mut store = Store::open(root.path()).unwrap();
        let revision = crate::config::revision("[[profiles]]\nname='fixture'\n".as_bytes());
        store
            .db
            .execute_batch(
                "CREATE TEMP TRIGGER reject_logs BEFORE INSERT ON logs
             BEGIN SELECT RAISE(ABORT, 'injected presentation log failure'); END;",
            )
            .unwrap();
        let operation = store
            .admit(
                "op",
                super::super::Request {
                    action: "execution.run".into(),
                    profile: Some("fixture".into()),
                    idempotency_key: "key".into(),
                    config_revision: revision.clone(),
                    params: json!({}),
                    latest_start_at: None,
                },
                10,
            )
            .unwrap();
        store
            .reserve_execution(
                "reserved",
                super::super::Request {
                    action: "execution.run".into(),
                    profile: Some("fixture".into()),
                    idempotency_key: "reserved-key".into(),
                    config_revision: revision,
                    params: json!({}),
                    latest_start_at: None,
                },
                11,
                json!({}),
            )
            .unwrap();
        store.event("operation", operation.notification()).unwrap();
        store.transition("op", Status::Preparing).unwrap();
        store.transition("op", Status::Running).unwrap();
        store
            .finish("op", Status::Succeeded, Some(json!({"ok":true})), None)
            .unwrap();
        store
            .finish("reserved", Status::Cancelled, None, None)
            .unwrap();
        assert_eq!(store.events(0, 100).unwrap().len(), 6);
        assert_eq!(store.list(None, 10).unwrap().len(), 2);
        assert!(!store.write_failed());
        assert_eq!(store.get("op").unwrap().unwrap().status, Status::Succeeded);
        assert!(store.append_log(&record("daemon", "显式失败")).is_err());
    }
}
