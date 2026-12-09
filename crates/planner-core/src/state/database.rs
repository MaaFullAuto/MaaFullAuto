//! SQLite schema and row operations shared by the store and the one-time importer.
use super::*;
use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;

pub(super) fn create(root: &Path, path: &Path) -> Result<()> {
    // Stage the completed database beside its destination. Use SQLite's default
    // rollback journal here so publication needs only one file, even after a crash.
    let staging = tempfile::Builder::new()
        .prefix("state-migration-")
        .tempfile_in(root)?;
    let mut db = Connection::open(staging.path())?;
    db.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE operations (
            id TEXT PRIMARY KEY NOT NULL,
            idempotency_key TEXT NOT NULL,
            profile TEXT,
            action TEXT NOT NULL,
            archived INTEGER NOT NULL CHECK (archived IN (0, 1)),
            payload TEXT NOT NULL
        );
        CREATE TABLE facts (
            namespace TEXT NOT NULL,
            key TEXT NOT NULL,
            version INTEGER NOT NULL CHECK (version >= 0),
            value TEXT NOT NULL,
            profile TEXT,
            PRIMARY KEY (namespace, key)
        ) WITHOUT ROWID;
        CREATE INDEX facts_profile ON facts(profile);
        CREATE TABLE configurations (revision TEXT PRIMARY KEY NOT NULL, content TEXT NOT NULL);
        CREATE TABLE config_edit (id INTEGER PRIMARY KEY CHECK (id = 1), payload TEXT NOT NULL);
        CREATE TABLE events (
            sequence INTEGER PRIMARY KEY,
            kind TEXT NOT NULL,
            profile TEXT,
            operation_id TEXT,
            payload TEXT NOT NULL
        );
        CREATE INDEX events_profile ON events(profile);
        CREATE INDEX events_operation ON events(operation_id);
        CREATE TABLE logs (
            sequence INTEGER PRIMARY KEY,
            channel TEXT NOT NULL,
            timestamp_seconds INTEGER,
            timestamp_nanos INTEGER,
            payload TEXT NOT NULL
        );
        CREATE INDEX logs_channel_sequence ON logs(channel, sequence);
        CREATE INDEX logs_timestamp ON logs(timestamp_seconds, timestamp_nanos, sequence);
        CREATE INDEX logs_channel_timestamp ON logs(channel, timestamp_seconds, timestamp_nanos, sequence);
        CREATE TABLE sequences (stream TEXT PRIMARY KEY NOT NULL, sequence INTEGER NOT NULL);
        INSERT INTO sequences VALUES ('events', 0), ('logs', 0);
        CREATE UNIQUE INDEX operations_idempotency ON operations(idempotency_key);
        CREATE INDEX operations_current ON operations(id) WHERE archived = 0;
        CREATE INDEX operations_profile ON operations(profile, id) WHERE archived = 1;
        CREATE INDEX operations_queue ON operations(id)
            WHERE archived = 1 AND action IN ('queue.run', 'schedule.run', 'queue.scheduled');
        PRAGMA user_version = 1;",
    )?;
    tx.commit()?;
    db.close().map_err(|(_, error)| error)?;
    staging.as_file().sync_all()?;
    staging
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(())
}

pub(super) fn json_column<T: DeserializeOwned>(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<T> {
    serde_json::from_str(row.get_ref(index)?.as_str()?).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            index,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

pub(super) fn get_operation(db: &Connection, id: &str) -> Result<Option<(Operation, bool)>> {
    Ok(db
        .prepare_cached("SELECT payload, archived FROM operations WHERE id = ?1")?
        .query_row([id], |row| Ok((json_column(row, 0)?, row.get(1)?)))
        .optional()?)
}

pub(super) fn write_operation(
    db: &Connection,
    operation: &Operation,
    archived: bool,
) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO operations (id, idempotency_key, profile, action, archived, payload)
         VALUES (?1, ?2, CASE WHEN ?5 THEN COALESCE((
             SELECT profile FROM facts WHERE namespace IN ('account.archive_owner', 'ledger.attempt')
                 AND key = ?1 ORDER BY namespace LIMIT 1
         ), ?3) ELSE ?3 END, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET idempotency_key = excluded.idempotency_key,
             profile = excluded.profile, action = excluded.action,
             archived = excluded.archived, payload = excluded.payload",
    )?.execute(params![operation.id, operation.request.idempotency_key, operation.request.profile,
        operation.request.action, archived, serde_json::to_string(operation)?])?;
    Ok(())
}

pub(super) fn get_fact(db: &Connection, namespace: &str, key: &str) -> Result<Option<Fact>> {
    Ok(db
        .prepare_cached("SELECT version, value FROM facts WHERE namespace = ?1 AND key = ?2")?
        .query_row([namespace, key], |row| {
            Ok(Fact {
                version: row.get(0)?,
                value: json_column(row, 1)?,
            })
        })
        .optional()?)
}

pub(super) fn set_fact(
    db: &Connection,
    namespace: &str,
    key: &str,
    fact: Option<&Fact>,
) -> Result<()> {
    if let Some(fact) = fact {
        db.prepare_cached(
            "INSERT INTO facts (namespace, key, version, value, profile) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(namespace, key) DO UPDATE SET version = excluded.version,
                 value = excluded.value, profile = excluded.profile",
        )?.execute(params![namespace, key, fact.version, serde_json::to_string(&fact.value)?,
            profile_edit::namespace(namespace).owner(key, &fact.value)])?;
    } else {
        db.prepare_cached("DELETE FROM facts WHERE namespace = ?1 AND key = ?2")?
            .execute([namespace, key])?;
    }
    if matches!(namespace, "account.archive_owner" | "ledger.attempt") {
        db.prepare_cached(
            "UPDATE operations SET profile = COALESCE((
                SELECT profile FROM facts WHERE namespace IN ('account.archive_owner', 'ledger.attempt')
                    AND key = ?1 ORDER BY namespace LIMIT 1
            ), json_extract(payload, '$.request.profile')) WHERE id = ?1 AND archived = 1",
        )?.execute([key])?;
    }
    Ok(())
}

pub(super) fn set_config_edit(db: &Connection, value: Option<&Value>) -> Result<()> {
    if let Some(value) = value {
        db.execute(
            "INSERT OR REPLACE INTO config_edit VALUES (1, ?1)",
            [serde_json::to_string(value)?],
        )?;
    } else {
        db.execute("DELETE FROM config_edit", [])?;
    }
    Ok(())
}

pub(super) fn next_sequence(db: &Connection, stream: &str) -> Result<u64> {
    db.prepare_cached(
        "UPDATE sequences SET sequence = sequence + 1 WHERE stream = ?1 AND sequence < 9223372036854775807
         RETURNING sequence",
    )?.query_row([stream], |row| row.get(0)).optional()?
        .ok_or_else(|| Error::Invalid(format!("{stream} sequence exhausted")))
}

#[cfg(test)]
pub(super) fn advance_sequence(db: &Connection, stream: &str, sequence: u64) -> Result<()> {
    db.prepare_cached("UPDATE sequences SET sequence = max(sequence, ?2) WHERE stream = ?1")?
        .execute(params![stream, sequence])?;
    Ok(())
}

pub(super) fn insert_event(db: &Connection, event: &Event) -> Result<()> {
    db.prepare_cached(
        "INSERT OR REPLACE INTO events (sequence, kind, profile, operation_id, payload)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?
    .execute(params![
        event.sequence,
        event.kind,
        event.data["profile"].as_str(),
        event.data["operation_id"].as_str(),
        serde_json::to_string(&event.data)?
    ])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_with_durable_wal_settings() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path()).unwrap();
        for (pragma, expected) in [
            ("synchronous", 2),
            ("foreign_keys", 1),
            ("busy_timeout", 5000),
        ] {
            let value: u32 = store
                .db
                .pragma_query_value(None, pragma, |row| row.get(0))
                .unwrap();
            assert_eq!(value, expected, "{pragma}");
        }
    }
}
