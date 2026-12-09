//! Single-writer durable facts, operations and event history.
mod cleanup;
mod database;
pub mod logs;
mod profile_edit;

pub use cleanup::{CleanupPolicy, CleanupReport, DEFAULT_MAX_EVENTS, compact_prepared_value};

use crate::{Error, Result, config::revision};
use database::*;
use fs2::FileExt;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Preparing,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    RecoveryRequired,
}
impl Status {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub action: String,
    pub profile: Option<String>,
    pub idempotency_key: String,
    pub config_revision: String,
    pub params: Value,
    /// UTC seconds. Only admission checks this; it is never an execution timeout.
    pub latest_start_at: Option<i64>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub id: String,
    pub request: Request,
    pub status: Status,
    pub cancel_requested: bool,
    pub result: Option<Value>,
    pub error: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub version: u64,
    pub value: Value,
}

const OPERATION_BINDINGS: [&str; 2] = ["execution", "maintenance.operation"];

pub struct Store {
    db: Connection,
    workspace: Option<PathBuf>,
    pending_alerts: RefCell<Vec<Event>>,
    write_failed: Cell<bool>,
    _lock: File,
}

impl Store {
    pub fn is_archived(&self, id: &str) -> Result<bool> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM operations WHERE id = ?1 AND archived = 1)",
            )?
            .query_row([id], |row| row.get(0))?)
    }

    /// A persistent SQLite storage failure requires the daemon to stop admitting work.
    pub fn write_failed(&self) -> bool {
        self.write_failed.get()
    }

    pub fn open_workspace(workspace: &Path) -> Result<Self> {
        Self::open(&workspace.join("state"))
    }

    /// Hold the exclusive lock across startup, migration and configuration edits.
    pub fn open(root: &Path) -> Result<Self> {
        let root = std::path::absolute(root)?;
        let workspace = root
            .parent()
            .filter(|_| root.ends_with("state"))
            .map(Path::to_owned);
        fs::create_dir_all(&root)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("state.lock"))?;
        lock.try_lock_exclusive()
            .map_err(|_| Error::Conflict("state directory is already open".into()))?;
        let path = root.join("state.db");
        if !path.try_exists()? {
            database::create(&root, &path)?;
        }
        let db = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
        let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != 1 {
            return Err(Error::Invalid(format!(
                "unsupported state database version: {version}"
            )));
        }
        let mode: String = db.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if mode != "wal" {
            return Err(Error::Invalid(format!(
                "could not enable WAL for state database: {mode}"
            )));
        }
        let mut store = Self {
            db,
            workspace,
            pending_alerts: RefCell::new(Vec::new()),
            write_failed: Cell::new(false),
            _lock: lock,
        };
        store.normalize_account_state()?;
        store.recover()?;
        store.recover_config_edit()?;
        Ok(store)
    }

    fn write<T>(&self, action: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let result = (|| {
            let tx = self.db.unchecked_transaction()?;
            let value = action(&tx)?;
            tx.commit()?;
            Ok(value)
        })();
        use rusqlite::ErrorCode::*;
        if matches!(&result, Err(Error::Sql(rusqlite::Error::SqliteFailure(sqlite, _)))
            if matches!(sqlite.code, SystemIoFailure | DiskFull | DatabaseCorrupt | NotADatabase | ReadOnly | CannotOpen))
        {
            self.write_failed.set(true);
        }
        result
    }

    pub fn get(&self, id: &str) -> Result<Option<Operation>> {
        Ok(get_operation(&self.db, id)?.map(|(operation, _)| operation))
    }

    pub fn find(&self, key: &str) -> Result<Option<Operation>> {
        Ok(self
            .db
            .prepare_cached("SELECT payload FROM operations WHERE idempotency_key = ?1")?
            .query_row([key], |row| json_column(row, 0))
            .optional()?)
    }

    /// Includes quarantined work. Coordinators must retain its resources.
    pub fn current(&self) -> Result<Vec<Operation>> {
        Ok(self
            .db
            .prepare_cached("SELECT payload FROM operations WHERE archived = 0 ORDER BY id")?
            .query_map([], |row| json_column(row, 0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Returns the original operation on exact retry, including after restart and archival.
    pub fn admit(&mut self, id: &str, request: Request, now: i64) -> Result<Operation> {
        if id.trim().is_empty()
            || request.action.trim().is_empty()
            || request.idempotency_key.trim().is_empty()
        {
            return Err(Error::Invalid(
                "operation id, action and idempotency key must be nonempty".into(),
            ));
        }
        if let Some(old) = self.find(&request.idempotency_key)? {
            if old.request != request {
                return Err(Error::Conflict(
                    "idempotency key has different parameters".into(),
                ));
            }
            return Ok(old);
        }
        if self.get(id)?.is_some() {
            return Err(Error::Conflict("operation id exists".into()));
        }
        if request.latest_start_at.is_some_and(|end| now > end) {
            return Err(Error::Invalid("admission deadline expired".into()));
        }
        let operation = Operation {
            id: id.into(),
            request,
            status: Status::Queued,
            cancel_requested: false,
            result: None,
            error: None,
        };
        self.write(|tx| write_operation(tx, &operation, false))?;
        Ok(operation)
    }
    pub fn transition(&mut self, id: &str, status: Status) -> Result<Operation> {
        self.transition_at(id, status, chrono::Utc::now().timestamp())
    }
    pub fn transition_at(&mut self, id: &str, status: Status, now: i64) -> Result<Operation> {
        let mut operation = self.required(id)?;
        if !matches!(
            (operation.status, status),
            (Status::Queued, Status::Preparing) | (Status::Preparing, Status::Running)
        ) {
            return Err(Error::Conflict("invalid operation transition".into()));
        }
        if operation.cancel_requested {
            return Err(Error::Conflict("cancellation has been requested".into()));
        }
        let expected = operation.status;
        operation.status = status;
        self.commit_control(
            &[],
            &[OperationChange {
                operation: operation.clone(),
                expected: Some(expected),
                at: now,
            }],
            &[],
        )?;
        Ok(operation)
    }
    /// Running cancellation is only a durable request; the worker must acknowledge actual stop.
    pub fn cancel(&mut self, id: &str) -> Result<Operation> {
        let mut operation = self.required(id)?;
        if operation.status == Status::RecoveryRequired {
            return Err(Error::Conflict(
                "quarantined operation requires explicit reconciliation".into(),
            ));
        }
        if operation.status.terminal() {
            return Ok(operation);
        }
        operation.cancel_requested = true;
        if operation.status == Status::Queued {
            operation.status = Status::Cancelled;
            self.archive(&operation)?;
        } else {
            self.write(|tx| write_operation(tx, &operation, false))?;
        }
        Ok(operation)
    }
    pub fn finish(
        &mut self,
        id: &str,
        status: Status,
        result: Option<Value>,
        error: Option<String>,
    ) -> Result<Operation> {
        self.finish_at(id, status, result, error, chrono::Utc::now().timestamp())
    }
    pub fn finish_at(
        &mut self,
        id: &str,
        status: Status,
        result: Option<Value>,
        error: Option<String>,
        now: i64,
    ) -> Result<Operation> {
        if !status.terminal() {
            return Err(Error::Invalid("finish requires terminal status".into()));
        }
        let mut operation = self.required(id)?;
        if operation.status == Status::RecoveryRequired {
            return Err(Error::Conflict(
                "quarantined operation requires explicit reconciliation".into(),
            ));
        }
        if operation.status.terminal() {
            if operation.status == status && operation.result == result && operation.error == error
            {
                return Ok(operation);
            }
            return Err(Error::Conflict(
                "operation already has a different terminal result".into(),
            ));
        }
        let expected = operation.status;
        operation.status = status;
        operation.result = result;
        operation.error = error;
        self.commit_control(
            &[],
            &[OperationChange {
                operation: operation.clone(),
                expected: Some(expected),
                at: now,
            }],
            &[],
        )?;
        Ok(operation)
    }
    /// Explicit evidence review is required before releasing quarantined resource ownership.
    pub fn resolve_recovery(
        &mut self,
        id: &str,
        status: Status,
        result: Option<Value>,
        evidence: &str,
    ) -> Result<Operation> {
        let mut operation = self.required(id)?;
        if operation.status != Status::RecoveryRequired
            || !status.terminal()
            || evidence.trim().is_empty()
        {
            return Err(Error::Invalid(
                "reconciliation requires quarantined work, terminal status and evidence".into(),
            ));
        }
        operation.status = status;
        operation.result = result;
        operation.error = Some(format!("reconciled: {evidence}"));
        self.archive(&operation)?;
        Ok(operation)
    }
    pub fn fact(&self, namespace: &str, key: &str) -> Result<Option<Fact>> {
        get_fact(&self.db, namespace, key)
    }

    /// Compare-and-swap current facts; None means the fact must not exist yet.
    pub fn put_fact(
        &mut self,
        namespace: &str,
        key: &str,
        expected: Option<u64>,
        value: Value,
    ) -> Result<Fact> {
        self.write(|tx| {
            if get_fact(tx, namespace, key)?.map(|fact| fact.version) != expected {
                return Err(Error::Conflict("fact version changed".into()));
            }
            let fact = Fact {
                version: next_version(expected)?,
                value,
            };
            set_fact(tx, namespace, key, Some(&fact))?;
            Ok(fact)
        })
    }

    fn required(&self, id: &str) -> Result<Operation> {
        self.get(id)?.ok_or_else(|| Error::NotFound(id.into()))
    }

    fn archive(&self, operation: &Operation) -> Result<()> {
        self.write(|tx| {
            archive_operation(tx, operation)?;
            write_event(tx, "operation", operation.notification())?;
            Ok(())
        })?;
        logs::project_operation(self, operation, None);
        Ok(())
    }

    fn normalize_account_state(&self) -> Result<()> {
        let mut latest = BTreeMap::<String, Value>::new();
        self.write(|tx| {
            tx.execute(
                "DELETE FROM facts WHERE namespace IN ('ledger.weekly', 'alert')
                   OR (namespace = 'ledger.stage' AND json_type(value, '$.is_raid') = 'false'
                       AND json_extract(value, '$.source') IS NOT 'execution')",
                [],
            )?;
            let credits: BTreeMap<_, _> = self.facts("ledger.credit_fight")?.into_iter().collect();
            for (key, fact) in &credits {
                let (Some(profile), Some(day)) = (fact.value["profile"].as_str(), fact.value["game_day"].as_str()) else {
                    continue;
                };
                chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
                    .map_err(|_| Error::Invalid("invalid legacy credit fight date".into()))?;
                let completed_at = fact.value["evidence"].as_array().into_iter().flatten()
                    .filter_map(|value| value["observed_at_ms"].as_u64()).max();
                if latest.get(profile)
                    .is_none_or(|previous| previous["last_completed_game_day"].as_str() < Some(day))
                {
                    latest.insert(profile.into(), json!({
                        "profile":profile,"last_completed_game_day":day,"completed_at_ms":completed_at
                    }));
                }
                set_fact(tx, "history.credit_fight", key, Some(fact))?;
                set_fact(tx, "ledger.credit_fight", key, None)?;
            }
            for (profile, value) in latest {
                let old = credits.get(&profile);
                if old.is_none_or(|old| {
                    old.value["last_completed_game_day"].as_str() < value["last_completed_game_day"].as_str()
                }) {
                    let version = next_version(old.map(|fact| fact.version))?;
                    set_fact(tx, "ledger.credit_fight", &profile, Some(&Fact { version, value }))?;
                }
            }
            Ok(())
        })
    }

    fn recover(&self) -> Result<()> {
        for mut operation in self.current()? {
            if operation.status.terminal() {
                self.archive(&operation)?;
            } else if matches!(operation.status, Status::Preparing | Status::Running) {
                operation.status = Status::RecoveryRequired;
                operation.result = None;
                operation.error = Some("daemon stopped before a durable terminal result; verify evidence before any new action; never automatically replayed".into());
                self.write(|tx| write_operation(tx, &operation, false))?;
            }
        }
        Ok(())
    }
}

fn archive_operation(tx: &Connection, operation: &Operation) -> Result<()> {
    write_operation(tx, operation, true)?;
    for namespace in OPERATION_BINDINGS {
        if let Some(fact) = get_fact(tx, namespace, &operation.id)? {
            for (field, kind) in [("dependencies", "runtime"), ("asset_dependencies", "asset")] {
                for dependency in fact.value[field].as_array().into_iter().flatten() {
                    let value = json!({"kind":kind,"dependency":dependency});
                    let key = revision(&serde_json::to_vec(&value)?);
                    if get_fact(tx, "history.dependency", &key)?.is_none() {
                        set_fact(
                            tx,
                            "history.dependency",
                            &key,
                            Some(&Fact { version: 1, value }),
                        )?;
                    }
                }
            }
            set_fact(tx, namespace, &operation.id, None)?;
        }
    }
    Ok(())
}

fn next_version(old: Option<u64>) -> Result<u64> {
    old.unwrap_or(0)
        .checked_add(1)
        .filter(|version| *version <= i64::MAX as u64)
        .ok_or_else(|| Error::Invalid("fact version exhausted".into()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub kind: String,
    pub data: Value,
}
impl Store {
    /// Reserve an immediate execution and all recovery/occupancy facts in the same SQLite transaction.
    /// It is marked Preparing before the caller can perform any external preparation.
    pub fn reserve_execution(
        &mut self,
        id: &str,
        request: Request,
        now: i64,
        binding: Value,
    ) -> Result<Operation> {
        if id.trim().is_empty()
            || request.action != "execution.run"
            || request.idempotency_key.trim().is_empty()
        {
            return Err(Error::Invalid("invalid immediate execution request".into()));
        }
        if let Some(old) = self.find(&request.idempotency_key)? {
            if old.request != request {
                return Err(Error::Conflict("idempotency parameters differ".into()));
            }
            return Ok(old);
        }
        if self.get(id)?.is_some() {
            return Err(Error::Conflict("operation id exists".into()));
        }
        if request.latest_start_at.is_some_and(|end| now > end) {
            return Err(Error::Invalid("admission deadline expired".into()));
        }
        let operation = Operation {
            id: id.into(),
            request,
            status: Status::Preparing,
            cancel_requested: false,
            result: None,
            error: None,
        };
        self.commit_control(
            &[FactChange {
                namespace: "execution".into(),
                key: id.into(),
                expected: None,
                value: Some(binding),
            }],
            &[OperationChange {
                operation: operation.clone(),
                expected: None,
                at: now,
            }],
            &[],
        )?;
        Ok(operation)
    }
    pub fn quarantine(&mut self, id: &str, reason: &str) -> Result<Operation> {
        let mut operation = self.required(id)?;
        if operation.status.terminal() {
            return Err(Error::Conflict("operation is already terminal".into()));
        }
        let changed = operation.status != Status::RecoveryRequired;
        operation.status = Status::RecoveryRequired;
        operation.error = Some(reason.into());
        self.write(|tx| {
            write_operation(tx, &operation, false)?;
            write_event(tx, "operation", operation.notification())?;
            Ok(())
        })?;
        if changed {
            logs::project_operation(self, &operation, None);
        }
        Ok(operation)
    }

    pub fn list(&self, after: Option<&str>, limit: usize) -> Result<Vec<Operation>> {
        if limit == 0 || limit > 1000 {
            return Err(Error::Invalid("operation limit out of range".into()));
        }
        let sql = if after.is_some() {
            "SELECT payload FROM operations WHERE id > ?1 ORDER BY id LIMIT ?2"
        } else {
            "SELECT payload FROM operations ORDER BY id LIMIT ?2"
        };
        Ok(self
            .db
            .prepare_cached(sql)?
            .query_map(params![after, limit], |row| json_column(row, 0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn event(&self, kind: &str, data: Value) -> Result<Event> {
        let event = if kind == "alert" {
            let event = Event {
                sequence: 0,
                kind: kind.into(),
                data,
            };
            self.pending_alerts.borrow_mut().push(event.clone());
            event
        } else {
            self.write(|tx| write_event(tx, kind, data))?
        };
        logs::project_committed(self, kind, &event.data);
        Ok(event)
    }

    /// Online-only notifications use sequence zero and leave the replay cursor unchanged.
    pub fn take_alerts(&self) -> Vec<Event> {
        std::mem::take(&mut *self.pending_alerts.borrow_mut())
    }

    pub fn events(&self, after: u64, limit: usize) -> Result<Vec<Event>> {
        if after > i64::MAX as u64 || limit == 0 || limit > 1000 {
            return Err(Error::Invalid("event cursor/limit out of range".into()));
        }
        Ok(self.db.prepare_cached(
            "SELECT sequence, kind, payload FROM events WHERE sequence > ?1 ORDER BY sequence LIMIT ?2"
        )?.query_map(params![after, limit], |row| Ok(Event {
            sequence: row.get(0)?, kind: row.get(1)?, data: json_column(row, 2)?,
        }))?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn facts(&self, namespace: &str) -> Result<Vec<(String, Fact)>> {
        Ok(self
            .db
            .prepare_cached(
                "SELECT key, version, value FROM facts WHERE namespace = ?1 ORDER BY key",
            )?
            .query_map([namespace], |row| {
                Ok((
                    row.get(0)?,
                    Fact {
                        version: row.get(1)?,
                        value: json_column(row, 2)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn configuration_revisions(&self) -> Result<Vec<String>> {
        Ok(self
            .db
            .prepare_cached("SELECT revision FROM configurations ORDER BY revision")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }
}

fn write_event(db: &Connection, kind: &str, data: Value) -> Result<Event> {
    let event = Event {
        sequence: next_sequence(db, "events")?,
        kind: kind.into(),
        data,
    };
    insert_event(db, &event)?;
    Ok(event)
}

impl Operation {
    /// Notifications carry a bounded identity/phase summary, never frozen attachments or task payloads.
    pub fn notification(&self) -> Value {
        serde_json::json!({"operation_id":self.id,"profile":self.request.profile,"status":self.status,"cancel_requested":self.cancel_requested})
    }
}
/// CAS changes committed with operation admission/control in one SQLite transaction.
#[derive(Debug, Clone)]
pub struct FactChange {
    pub namespace: String,
    pub key: String,
    pub expected: Option<u64>,
    pub value: Option<Value>,
}
#[derive(Debug, Clone)]
pub struct OperationChange {
    pub operation: Operation,
    pub expected: Option<Status>,
    /// Clock supplied by the single writer, persisted with the operation transition.
    pub at: i64,
}
impl Store {
    pub fn commit_control(
        &mut self,
        facts: &[FactChange],
        operations: &[OperationChange],
        events: &[(&str, Value)],
    ) -> Result<()> {
        self.write(|tx| {
            for change in facts {
                let old = get_fact(tx, &change.namespace, &change.key)?.map(|fact| fact.version);
                if old != change.expected {
                    return Err(Error::Conflict("control fact version changed".into()));
                }
                let fact = change
                    .value
                    .as_ref()
                    .map(|value| {
                        Ok::<_, Error>(Fact {
                            version: next_version(old)?,
                            value: value.clone(),
                        })
                    })
                    .transpose()?;
                set_fact(tx, &change.namespace, &change.key, fact.as_ref())?;
            }
            for change in operations {
                let operation = &change.operation;
                match get_operation(tx, &operation.id)? {
                    Some((old, false)) if Some(old.status) == change.expected => {
                        if old.request != operation.request {
                            return Err(Error::Conflict(
                                "accepted operation request is immutable".into(),
                            ));
                        }
                    }
                    None if change.expected.is_none() => {
                        if self.find(&operation.request.idempotency_key)?.is_some() {
                            return Err(Error::Conflict(
                                "operation idempotency key already exists".into(),
                            ));
                        }
                    }
                    _ => return Err(Error::Conflict("control operation state changed".into())),
                }
                let previous = get_fact(tx, "operation.clock", &operation.id)?;
                let version = next_version(previous.as_ref().map(|fact| fact.version))?;
                let mut clock = previous.map(|fact| fact.value).unwrap_or_else(
                    || json!({"created_at":change.at,"started_at":null,"finished_at":null}),
                );
                if operation.status == Status::Running && clock["started_at"].is_null() {
                    clock["started_at"] = change.at.into();
                }
                if operation.status.terminal() {
                    clock["finished_at"] = change.at.into();
                }
                set_fact(
                    tx,
                    "operation.clock",
                    &operation.id,
                    Some(&Fact {
                        version,
                        value: clock,
                    }),
                )?;
                if operation.status.terminal() {
                    archive_operation(tx, operation)?;
                } else {
                    write_operation(tx, operation, false)?;
                    write_event(tx, "operation", operation.notification())?;
                }
            }
            for (kind, data) in events {
                if *kind != "alert" {
                    write_event(tx, kind, data.clone())?;
                }
            }
            for change in operations
                .iter()
                .filter(|change| change.operation.status.terminal())
            {
                write_event(tx, "operation", change.operation.notification())?;
            }
            Ok(())
        })?;
        for (kind, data) in events {
            if *kind == "alert" {
                self.event(kind, data.clone())?;
            } else {
                logs::project_committed(self, kind, data);
            }
        }
        for change in operations {
            if change.expected != Some(change.operation.status) {
                // The legacy archive projected completion at publication time.
                let at = (!change.operation.status.terminal()).then_some(change.at);
                logs::project_operation(self, &change.operation, at);
            }
        }
        Ok(())
    }

    pub fn operation_view(&self, operation: &Operation) -> Result<Value> {
        let mut view = serde_json::to_value(operation)?;
        let clock = self
            .fact("operation.clock", &operation.id)?
            .map(|fact| fact.value)
            .unwrap_or(Value::Null);
        for field in ["created_at", "started_at", "finished_at"] {
            view[field] = clock[field].clone();
        }
        view["worker"] = self
            .fact("worker", &operation.id)?
            .map(|fact| fact.value)
            .unwrap_or(Value::Null);
        Ok(view)
    }
}
