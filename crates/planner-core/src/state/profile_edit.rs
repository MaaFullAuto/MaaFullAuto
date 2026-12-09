//! Recoverable edits spanning TOML, credentials, and the state database.
use super::*;
use crate::config::{
    Snapshot, credentials::CredentialEdit, valid_profile_name, workspace::no_link,
};
use std::collections::BTreeSet;

#[derive(Default, Serialize, Deserialize)]
struct ProfileArchive {
    ids: BTreeSet<String>,
    // Paths relative to daily-inputs, limited to one numbered member of a shared batch.
    queue_inputs: BTreeSet<PathBuf>,
    // Direct child directory names under diagnostics/ referenced by this profile's history.
    diagnostic_dirs: BTreeSet<String>,
}

impl Store {
    pub fn orphan_profiles(&self, snapshot: &Snapshot) -> Result<BTreeSet<String>> {
        let mut profiles = self.known_profiles()?;
        for profile in &snapshot.config.profiles {
            profiles.remove(&profile.name);
        }
        Ok(profiles)
    }

    fn known_profiles(&self) -> Result<BTreeSet<String>> {
        let mut profiles = BTreeSet::new();
        let mut statement = self.db.prepare_cached(
            "SELECT DISTINCT profile FROM operations WHERE archived = 1 AND profile IS NOT NULL
             UNION SELECT DISTINCT substr(channel, 9) FROM logs WHERE channel GLOB 'profile:*'",
        )?;
        for profile in statement.query_map([], |row| row.get(0))? {
            profiles.insert(profile?);
        }
        let mut statement = self.db.prepare_cached(
            "SELECT DISTINCT namespace, profile FROM facts WHERE profile IS NOT NULL",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if namespace(&row.get::<_, String>(0)?).mutable_profile_state() {
                profiles.insert(row.get(1)?);
            }
        }
        Ok(profiles)
    }

    pub fn edit_profile(
        &mut self,
        path: &Path,
        content: &str,
        expected: &str,
        old: &str,
        new: Option<&str>,
    ) -> Result<Snapshot> {
        let absolute = std::path::absolute(path)?;
        let path = absolute.as_path();
        self.recover_config_edit()?;
        if self.current()?.iter().any(|o| !o.status.terminal()) {
            return Err(Error::Conflict(
                "请等待后台任务结束（含待恢复任务），再删除或重命名账号".into(),
            ));
        }
        let previous = Snapshot::load(path)?;
        let updated = Snapshot::parse(content, path)?;
        let orphan_removal = new.is_none()
            && previous.revision == updated.revision
            && self.orphan_profiles(&previous)?.contains(old)
            && !previous
                .config
                .profiles
                .iter()
                .any(|p| p.name.to_lowercase() == old.to_lowercase());
        if !previous.config.profiles.iter().any(|p| p.name == old) && !orphan_removal
            || updated.config.profiles.iter().any(|p| p.name == old)
            || new.is_some_and(|new| {
                !updated.config.profiles.iter().any(|p| p.name == new)
                    || previous
                        .config
                        .profiles
                        .iter()
                        .any(|p| p.name != old && p.name.eq_ignore_ascii_case(new))
            })
        {
            return Err(Error::Conflict("invalid account identity change".into()));
        }
        if let Some(new) = new
            && self.known_profiles()?.contains(new)
        {
            return Err(Error::Conflict(
                "target profile name has existing state or history".into(),
            ));
        }
        if previous.revision != expected {
            return Err(Error::Conflict("configuration revision changed".into()));
        }
        let auth_dir = &previous.config.skland.auth_dir;
        let credentials = if orphan_removal && !crate::config::valid_profile_name(old) {
            None // Older state keys may be arbitrary strings and cannot name a credential file.
        } else {
            CredentialEdit::lock(auth_dir, old, new)?
        };
        let edit_credential = credentials
            .as_ref()
            .map(CredentialEdit::planned)
            .transpose()?
            .unwrap_or(false);
        let archive = self.profile_archive(old, new.is_none())?;
        self.publish_config_edit(path, &updated, expected, serde_json::json!({
            "old":old,"new":new,"move_credential":edit_credential,"auth_dir":auth_dir,"archive":archive
        }), credentials.as_ref())
    }

    /// Timetable IDs are also the keys of the last-fired clock. Recover both sides of a rename together.
    pub fn rename_schedules(
        &mut self,
        path: &Path,
        updated: &Snapshot,
        expected: &str,
        renames: &BTreeMap<String, String>,
    ) -> Result<Snapshot> {
        self.recover_config_edit()?;
        self.publish_config_edit(
            path,
            updated,
            expected,
            serde_json::json!({"schedule_renames":renames}),
            None,
        )
    }

    fn publish_config_edit(
        &mut self,
        path: &Path,
        updated: &Snapshot,
        expected: &str,
        mut intent: Value,
        credentials: Option<&CredentialEdit>,
    ) -> Result<Snapshot> {
        intent["path"] = json!(std::path::absolute(path)?);
        intent["content"] = json!(updated.content);
        intent["expected"] = json!(expected);
        self.write(|tx| set_config_edit(tx, Some(&intent)))?;
        let result = crate::config::publish_source(path, &updated.content, Some(expected));
        if result.is_err()
            && Snapshot::load(path)
                .ok()
                .is_none_or(|snapshot| snapshot.revision != updated.revision)
        {
            self.write(|tx| set_config_edit(tx, None))?;
        } else if let Some(snapshot) = self.finish_config_edit(credentials)? {
            return Ok(snapshot);
        }
        result
    }

    /// Complete or abandon a durable identity edit before admitting new work.
    pub fn recover_config_edit(&mut self) -> Result<Option<Snapshot>> {
        self.finish_config_edit(None)
    }

    fn config_edit(&self) -> Result<Option<Value>> {
        Ok(self
            .db
            .query_row("SELECT payload FROM config_edit", [], |row| {
                json_column(row, 0)
            })
            .optional()?)
    }

    fn finish_config_edit(&mut self, locked: Option<&CredentialEdit>) -> Result<Option<Snapshot>> {
        let Some(edit) = self.config_edit()? else {
            return Ok(None);
        };
        let required = |field| {
            edit[field].as_str().ok_or_else(|| {
                Error::Invalid(format!("missing {field} in pending configuration edit"))
            })
        };
        let path = Path::new(required("path")?);
        let current = Snapshot::load(path)?;
        let applied = current.revision == Snapshot::parse(required("content")?, path)?.revision;
        if !applied {
            if current.revision != required("expected")? {
                return Err(Error::Conflict(
                    "unfinished identity edit conflicts with configuration".into(),
                ));
            }
            self.write(|tx| set_config_edit(tx, None))?;
            return Ok(None);
        }

        if let Some(renames) = edit.get("schedule_renames") {
            let renames: BTreeMap<String, String> = serde_json::from_value(renames.clone())?;
            self.write(|tx| {
                // Read every source before changing any clock, including when names are exchanged.
                let mut clocks = Vec::new();
                for (old, new) in &renames {
                    clocks.push((new, get_fact(tx, "planning.last_trigger", old)?));
                }
                for old in renames.keys() {
                    set_fact(tx, "planning.last_trigger", old, None)?;
                }
                for (new, fact) in clocks {
                    set_fact(tx, "planning.last_trigger", new, fact.as_ref())?;
                }
                set_config_edit(tx, None)
            })?;
            return Ok(Some(current));
        }

        let old = required("old")?;
        let new = edit["new"].as_str();
        let archive: Option<ProfileArchive> = serde_json::from_value(edit["archive"].clone())?;
        if edit["move_credential"] == true {
            let acquired;
            let guard = if locked.is_some() {
                locked
            } else {
                let dir = edit["auth_dir"]
                    .as_str()
                    .map(Path::new)
                    .unwrap_or(&current.config.skland.auth_dir);
                acquired = CredentialEdit::lock(dir, old, new)?;
                acquired.as_ref()
            };
            if let Some(guard) = guard {
                guard.finish()?;
            } else if new.is_some() {
                return Err(Error::Conflict(
                    "credential directory missing during profile rename".into(),
                ));
            }
        }
        // The durable intent keeps external file edits retryable until the database commit.
        if let (Some(archive), None, Some(workspace)) = (&archive, new, &self.workspace) {
            archive.remove_files(workspace)?;
        }
        self.write(|tx| {
            if let Some(archive) = &archive {
                edit_events(tx, old, new, &archive.ids)?;
                if let Some(new) = new {
                    let owner = Fact {
                        version: 1,
                        value: json!({"profile":new}),
                    };
                    for id in &archive.ids {
                        set_fact(tx, "account.archive_owner", id, Some(&owner))?;
                    }
                } else {
                    delete_operations(tx, &archive.ids)?;
                }
            }
            edit_facts(tx, old, new, archive.as_ref().map(|archive| &archive.ids))?;
            edit_logs(tx, old, new)?;
            set_config_edit(tx, None)
        })?;
        Ok(Some(current))
    }

    fn profile_archive(&self, profile: &str, deleting: bool) -> Result<ProfileArchive> {
        let mut archive = ProfileArchive::default();
        let mut query = self
            .db
            .prepare_cached("SELECT id FROM operations WHERE archived = 1 AND profile = ?1")?;
        for id in query.query_map([profile], |row| row.get(0))? {
            archive.ids.insert(id?);
        }
        if deleting {
            if let Some(workspace) = &self.workspace {
                let mut queue_inputs = BTreeSet::new();
                for id in &archive.ids {
                    let operation = self.required(id)?;
                    if let Some(row) = operation
                        .result
                        .as_ref()
                        .and_then(|value| value.get("daily_archive"))
                    {
                        collect_queue_inputs(workspace, row, &mut queue_inputs);
                    }
                }
                for (_, fact) in self.facts("daily.occurrence")? {
                    if fact.value["profile"] == profile {
                        collect_queue_inputs(workspace, &fact.value, &mut queue_inputs);
                    }
                }
                archive.queue_inputs = queue_inputs;
            }
            for (id, fact) in self.facts("ledger.attempt")? {
                if fact.value["profile"] == profile && !self.is_archived(&id)? {
                    archive.ids.insert(id);
                }
            }
            if let Some(fact) = self.fact("account.history", profile)? {
                let diag_root = self
                    .workspace
                    .as_ref()
                    .and_then(|w| w.join("diagnostics").canonicalize().ok());
                for entry in fact.value.as_array().into_iter().flatten() {
                    if let Some(id) = entry["attemptId"].as_str()
                        && !self.is_archived(id)?
                    {
                        archive.ids.insert(id.to_owned());
                    }
                    if let Some(diag_root) = &diag_root {
                        for path in entry["callbackLogs"].as_array().into_iter().flatten() {
                            let Some(path) = path.as_str() else { continue };
                            if let Ok(canon) = Path::new(path).canonicalize()
                                && let Ok(rel) = canon.strip_prefix(diag_root)
                                && let Some(first) = rel.components().next()
                                && let Some(name) = first.as_os_str().to_str()
                                && valid_profile_name(name)
                            {
                                archive.diagnostic_dirs.insert(name.to_owned());
                            }
                        }
                    }
                }
            }
        }
        Ok(archive)
    }
}

fn edit_facts(
    db: &Connection,
    old: &str,
    new: Option<&str>,
    archive: Option<&BTreeSet<String>>,
) -> Result<()> {
    let mut statement = db.prepare(
        "SELECT namespace, key, value FROM facts WHERE profile = ?1
         UNION ALL
         SELECT namespace, key, value FROM facts
         WHERE ?2 AND profile IS NOT ?1 AND namespace IN
             ('daily.gc', 'daily.history', 'execution', 'maintenance.operation', 'operation.clock', 'worker')",
    )?;
    let mut rows = statement.query(params![old, new.is_none() && archive.is_some()])?;
    let mut edits = Vec::new();
    while let Some(row) = rows.next()? {
        let namespace_name: String = row.get(0)?;
        let key: String = row.get(1)?;
        let mut value: Value = json_column(row, 2)?;
        let policy = namespace(&namespace_name);
        let owned = policy.mutable_profile_state() && policy.owner(&key, &value) == Some(old);
        let referenced = new.is_none()
            && archive.is_some_and(|ids| policy.references_archive(&key, &value, ids));
        if new.is_some() && !policy.renames_profile_state() || !owned && !referenced {
            continue;
        }
        let replacement = new.map(|name| {
            replace_profile(&mut value, old, name);
            (
                policy.renamed_key(key.clone(), &value, name),
                Fact { version: 1, value },
            )
        });
        edits.push((namespace_name, key, replacement));
    }
    for (namespace, key, replacement) in edits {
        set_fact(db, &namespace, &key, None)?;
        if let Some((key, fact)) = replacement {
            set_fact(db, &namespace, &key, Some(&fact))?;
        }
    }
    Ok(())
}

pub(super) fn edit_logs(db: &Connection, old: &str, new: Option<&str>) -> Result<()> {
    let channel = format!("profile:{old}");
    if let Some(new) = new {
        db.execute(
            "UPDATE logs SET channel = ?1 WHERE channel = ?2",
            [format!("profile:{new}"), channel],
        )?;
    } else {
        db.execute("DELETE FROM logs WHERE channel = ?1", [channel])?;
    }
    Ok(())
}

pub(super) fn edit_events(
    db: &Connection,
    old: &str,
    new: Option<&str>,
    ids: &BTreeSet<String>,
) -> Result<()> {
    let members = serde_json::to_string(ids)?;
    if let Some(new) = new {
        db.execute(
            "UPDATE events SET profile = ?3, payload = json_set(payload, '$.profile', ?3)
             WHERE profile = ?1 OR (profile IS NOT NULL AND operation_id IN (SELECT value FROM json_each(?2)))",
            params![old, members, new],
        )?;
    } else {
        db.execute(
            "DELETE FROM events WHERE profile = ?1 OR operation_id IN (SELECT value FROM json_each(?2))",
            params![old, members],
        )?;
        let mut statement = db.prepare(
            "SELECT sequence, payload FROM events WHERE json_type(payload, '$.members') = 'array'",
        )?;
        let mut rows = statement.query([])?;
        let mut updates = Vec::new();
        while let Some(row) = rows.next()? {
            let mut data = json_column(row, 1)?;
            if remove_members(&mut data, ids) {
                updates.push((row.get::<_, u64>(0)?, serde_json::to_string(&data)?));
            }
        }
        for (sequence, payload) in updates {
            db.execute(
                "UPDATE events SET payload = ?1 WHERE sequence = ?2",
                params![payload, sequence],
            )?;
        }
    }
    Ok(())
}

fn delete_operations(db: &Connection, ids: &BTreeSet<String>) -> Result<()> {
    db.execute(
        "DELETE FROM operations WHERE archived = 1 AND id IN (SELECT value FROM json_each(?1))",
        [serde_json::to_string(ids)?],
    )?;
    let mut statement = db.prepare(
        "SELECT payload FROM operations WHERE archived = 1 AND action IN ('queue.run', 'schedule.run', 'queue.scheduled')",
    )?;
    let mut rows = statement.query([])?;
    let mut updates = Vec::new();
    while let Some(row) = rows.next()? {
        let mut operation: Operation = json_column(row, 0)?;
        if operation
            .result
            .as_mut()
            .is_some_and(|value| remove_members(value, ids))
        {
            updates.push(operation);
        }
    }
    for operation in updates {
        write_operation(db, &operation, true)?;
    }
    Ok(())
}

impl ProfileArchive {
    fn remove_files(&self, workspace: &Path) -> Result<()> {
        for id in self.ids.iter().filter(|id| valid_profile_name(id)) {
            remove_directory(&workspace.join("work"), Path::new(id))?;
            remove_directory(&workspace.join("operations"), Path::new(id))?;
            if !id.starts_with("queue-") {
                remove_directory(&workspace.join("daily-inputs"), Path::new(id))?;
            }
        }
        for dir in self
            .diagnostic_dirs
            .iter()
            .filter(|name| valid_profile_name(name))
        {
            remove_directory(&workspace.join("diagnostics"), Path::new(dir))?;
        }
        for path in &self.queue_inputs {
            if !queue_member(path) {
                return Err(Error::Invalid("invalid queue input directory".into()));
            }
            let base = workspace.join("daily-inputs");
            remove_directory(&base, path)?;
            if let Some(parent) = path.parent() {
                match fs::remove_dir(base.join(parent)) {
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
                        ) => {}
                    result => result?,
                }
            }
        }
        Ok(())
    }
}

fn collect_queue_inputs(workspace: &Path, row: &Value, paths: &mut BTreeSet<PathBuf>) {
    let Some(position) = row["queue"]["position"].as_u64() else {
        return;
    };
    let base = workspace.join("daily-inputs");
    for file in row["definition"]["files"].as_array().into_iter().flatten() {
        let Some(relative) = file["path"]
            .as_str()
            .and_then(|s| Path::new(s).parent())
            .and_then(|dir| dir.strip_prefix(&base).ok())
        else {
            continue;
        };
        if queue_member(relative)
            && relative.file_name().and_then(|s| s.to_str()) == Some(&position.to_string())
        {
            paths.insert(relative.to_owned());
        }
    }
}

fn remove_members(value: &mut Value, ids: &BTreeSet<String>) -> bool {
    let Some(members) = value.get_mut("members").and_then(Value::as_array_mut) else {
        return false;
    };
    let before = members.len();
    members.retain(|m| {
        !m["operation_id"]
            .as_str()
            .is_some_and(|id| ids.contains(id))
    });
    members.len() != before
}

fn queue_member(path: &Path) -> bool {
    let mut parts = path.iter().filter_map(|p| p.to_str());
    let group = parts.next().and_then(|s| s.strip_prefix("queue-"));
    group.is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric()))
        && parts
            .next()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
        && parts.next().is_none()
}

fn remove_directory(base: &Path, relative: &Path) -> Result<()> {
    let directory = base.join(relative);
    for ancestor in directory.ancestors() {
        no_link(ancestor)?;
    }
    match fs::remove_dir_all(directory) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}
fn replace_profile(v: &mut Value, old: &str, new: &str) {
    match v {
        Value::Object(map) => {
            if map.get("profile").and_then(Value::as_str) == Some(old) {
                map.insert("profile".into(), new.into());
            }
            for value in map.values_mut() {
                replace_profile(value, old, new);
            }
        }
        Value::Array(items) => {
            for value in items {
                replace_profile(value, old, new);
            }
        }
        _ => (),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Unchanged,
    Profile,
    DailyOverride,
    Stage,
    Reopen,
    Activity,
    Roi,
    Weekly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProfileEdit {
    Immutable,
    Mutable,
    DeleteOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArchiveReference {
    None,
    Key,
    OperationId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Namespace {
    key: Key,
    edit: ProfileEdit,
    archive: ArchiveReference,
}

pub(super) fn namespace(name: &str) -> Namespace {
    use ArchiveReference::{Key as OperationKey, None, OperationId};
    use Key::{Activity, DailyOverride, Profile, Reopen, Roi, Stage, Unchanged, Weekly};
    use ProfileEdit::{DeleteOnly, Immutable, Mutable};

    let (key, edit, archive) = match name {
        "account.archive_owner" => (Unchanged, DeleteOnly, None),
        "account.history" => (Profile, Mutable, None),
        "account.login"
        | "daily.audit_clock"
        | "daily.audit_generation"
        | "daily.intent"
        | "daily.issues"
        | "daily.observation"
        | "daily.pause"
        | "game.resource.pending"
        | "game.resource.ready"
        | "ledger.credit_fight"
        | "ledger.friend_visit" => (Profile, Mutable, None),
        "daily.gc" | "daily.history" => (Unchanged, Mutable, OperationId),
        "daily.override" => (DailyOverride, Mutable, None),
        "daily.intent.history" | "history.credit_fight" | "ledger.attempt" | "ledger.processed" => {
            (Unchanged, Mutable, None)
        }
        "history.dependency" => (Unchanged, Immutable, None),
        "ledger.navigation" | "ledger.reward" | "ledger.shop" => (Activity, Mutable, None),
        "ledger.reopen" => (Reopen, Mutable, None),
        "ledger.roi" => (Roi, Mutable, None),
        "ledger.stage" => (Stage, Mutable, None),
        "ledger.weekly" => (Weekly, Mutable, None),
        "maintenance.login" => (Unchanged, Mutable, None),
        "operation.clock" => (Unchanged, Immutable, OperationKey),
        "execution" | "maintenance.operation" => (Unchanged, Immutable, OperationKey),
        "worker" => (Unchanged, Immutable, OperationKey),
        // Older stores and direct Store callers can contain additional namespaces.
        _ if name.starts_with("account.")
            || name.starts_with("daily.")
            || name.starts_with("ledger.") =>
        {
            (Unchanged, Mutable, None)
        }
        _ => (Unchanged, Immutable, None),
    };
    Namespace { key, edit, archive }
}

impl Namespace {
    pub(super) fn owner<'a>(self, key: &'a str, value: &'a Value) -> Option<&'a str> {
        if self.key == Key::Profile {
            Some(key)
        } else {
            value.get("profile").and_then(Value::as_str)
        }
    }

    pub(super) fn mutable_profile_state(self) -> bool {
        self.edit != ProfileEdit::Immutable
    }

    pub(super) fn renames_profile_state(self) -> bool {
        self.edit == ProfileEdit::Mutable
    }

    pub(super) fn references_archive(
        self,
        key: &str,
        value: &Value,
        ids: &BTreeSet<String>,
    ) -> bool {
        match self.archive {
            ArchiveReference::None => false,
            ArchiveReference::Key => ids.contains(key),
            ArchiveReference::OperationId => value["operation_id"]
                .as_str()
                .is_some_and(|id| ids.contains(id)),
        }
    }

    pub(super) fn renamed_key(self, key: String, value: &Value, new: &str) -> String {
        match self.key {
            Key::Profile => new.into(),
            Key::DailyOverride => {
                let schedule = value["schedule_id"].as_str();
                match (schedule, value["queue"].as_bool()) {
                    (Some(schedule), Some(true)) => format!("schedule:{schedule}:{new}"),
                    (Some(schedule), Some(false)) => format!("profile:{new}:{schedule}"),
                    _ => key,
                }
            }
            _ => ledger_key(self.key, value).unwrap_or(key),
        }
    }
}

fn ledger_key(key: Key, value: &Value) -> Option<String> {
    let profile = value["profile"].as_str()?;
    let parts = match key {
        Key::Reopen => return reopen_key(value, profile),
        Key::Stage => vec![
            profile,
            value["activity_id"].as_str()?,
            value["stage_id"].as_str()?,
            if value["is_raid"] == true {
                "raid"
            } else {
                "normal"
            },
        ],
        Key::Activity => vec![profile, value["activity_id"].as_str()?],
        Key::Roi => vec![profile, value["roi_key"].as_str()?],
        Key::Weekly => vec![profile, value["stage"].as_str()?],
        Key::Unchanged | Key::Profile | Key::DailyOverride => return None,
    };
    Some(revision(&serde_json::to_vec(&parts).ok()?))
}

fn reopen_key(value: &Value, profile: &str) -> Option<String> {
    let start = value["available_from"].as_i64()?.to_string();
    let end = value["available_until"].as_i64()?.to_string();
    let parts = [
        profile,
        value["activity_id"].as_str()?,
        &start,
        &end,
        value["stage_id"].as_str()?,
        if value["is_raid"].as_bool()? {
            "raid"
        } else {
            "normal"
        },
    ];
    Some(revision(&serde_json::to_vec(&parts).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn setup() -> (tempfile::TempDir, std::path::PathBuf, Store, String) {
        setup_named("old")
    }
    fn setup_named(name: &str) -> (tempfile::TempDir, std::path::PathBuf, Store, String) {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config.toml");
        let content = crate::config::workspace::Documents {
            daemon: crate::config::workspace::DEFAULT_CONFIG.into(),
            accounts: [(name.into(), format!("name='{name}'\nenabled=false\n"))].into(),
        }
        .encode()
        .unwrap();
        crate::config::publish_source(&config, &content, None).unwrap();
        let store = Store::open_workspace(temp.path()).unwrap();
        (temp, config, store, content)
    }
    fn rename_account(source: &str, old: &str, new: &str) -> String {
        let mut docs = crate::config::workspace::Documents::decode(source).unwrap();
        let account = docs.accounts.remove(old).unwrap();
        docs.accounts.insert(
            new.into(),
            account.replace(&format!("name='{old}'"), &format!("name='{new}'")),
        );
        docs.encode().unwrap()
    }
    #[test]
    fn interrupted_timetable_swap_recovers_clocks_only_when_published() {
        for published in [false, true] {
            let (dir, path, mut store, content) = setup();
            let mut docs = crate::config::workspace::Documents::decode(&content).unwrap();
            docs.daemon.push_str("\n[[planning.schedules]]\nid='甲'\nemulator='one'\n[[planning.schedules]]\nid='乙'\nemulator='two'\n");
            let previous =
                crate::config::publish_source(&path, &docs.encode().unwrap(), None).unwrap();
            let mut plan = docs.planning().unwrap();
            plan.schedules[0].id = "乙".into();
            plan.schedules[1].id = "甲".into();
            docs.set_planning(&plan).unwrap();
            let updated = docs.encode().unwrap();
            for (key, value) in [("甲", 10), ("乙", 20), ("无关", 30)] {
                store
                    .put_fact("planning.last_trigger", key, None, json!(value))
                    .unwrap();
            }
            set_config_edit(&store.db, Some(&json!({"path":path,"expected":previous.revision,"content":updated,"schedule_renames":{"甲":"乙","乙":"甲"}}))).unwrap();
            if published {
                crate::config::publish_source(&path, &updated, Some(&previous.revision)).unwrap();
            }
            drop(store);
            let store = Store::open_workspace(dir.path()).unwrap();
            let clock = |id| {
                store
                    .fact("planning.last_trigger", id)
                    .unwrap()
                    .unwrap()
                    .value
            };
            assert_eq!(
                (clock("甲"), clock("乙")),
                if published {
                    (json!(20), json!(10))
                } else {
                    (json!(10), json!(20))
                }
            );
            assert_eq!(clock("无关"), 30);
            assert!(store.config_edit().unwrap().is_none());
        }
    }
    #[test]
    fn orphan_warning_and_explicit_cleanup_preserve_configured_state() {
        let (_dir, path, mut store, content) = setup();
        store
            .put_fact("daily.pause", "other", None, json!({"paused":true}))
            .unwrap();
        store
            .put_fact("account.login", "old", None, json!({"profile":"old"}))
            .unwrap();
        let snapshot = Snapshot::load(&path).unwrap();
        assert_eq!(
            store
                .orphan_profiles(&snapshot)
                .unwrap()
                .into_iter()
                .collect::<Vec<_>>(),
            ["other"]
        );
        store
            .edit_profile(&path, &content, &snapshot.revision, "other", None)
            .unwrap();
        assert!(store.orphan_profiles(&snapshot).unwrap().is_empty());
        assert!(store.fact("account.login", "old").unwrap().is_some());
        assert_eq!(Snapshot::load(&path).unwrap().revision, snapshot.revision);
    }

    #[test]
    fn rename_moves_keyed_projections_and_ledger_but_preserves_other_accounts() {
        let (_temp, path, mut store, old) = setup();
        store
            .put_fact(
                "account.login",
                "old",
                None,
                json!({"profile":"old","observedAt":12}),
            )
            .unwrap();
        store
            .put_fact(
                "account.history",
                "old",
                None,
                json!([{"profile":"old","attemptId":"evidence"}]),
            )
            .unwrap();
        store
            .put_fact(
                "daily.pause",
                "old",
                None,
                json!({"profile":"old","paused":true}),
            )
            .unwrap();
        let stage = json!({"profile":"old","activity_id":"event","stage_id":"1-7","is_raid":false});
        store
            .put_fact(
                "ledger.friend_visit",
                "old",
                None,
                json!({"profile":"old","last_completed_game_day":"2026-11-16"}),
            )
            .unwrap();
        let key = revision(br#"["old","event","1-7","normal"]"#);
        store.put_fact("ledger.stage", &key, None, stage).unwrap();
        store
            .put_fact("maintenance.clock", "old", None, json!({"unrelated":true}))
            .unwrap();
        store
            .put_fact(
                "maintenance.operation",
                "archived",
                None,
                json!({"profile":"old"}),
            )
            .unwrap();
        store
            .append_log(&logs::LogRecord {
                timestamp: "2026-11-16T01:17:00Z".into(),
                level: "info".into(),
                channel: "profile:old".into(),
                message: "记录".into(),
                stage: None,
            })
            .unwrap();
        let content = rename_account(&old, "old", "new");
        store
            .edit_profile(
                &path,
                &content,
                &revision(old.as_bytes()),
                "old",
                Some("new"),
            )
            .unwrap();
        assert_eq!(
            store
                .logs(0, 10, Some("profile:new"))
                .unwrap()
                .entries
                .len(),
            1
        );
        assert!(
            store
                .logs(0, 10, Some("profile:old"))
                .unwrap()
                .entries
                .is_empty()
        );
        assert!(store.fact("account.login", "old").unwrap().is_none());
        assert!(store.fact("ledger.friend_visit", "old").unwrap().is_none());
        assert_eq!(
            store
                .fact("ledger.friend_visit", "new")
                .unwrap()
                .unwrap()
                .value["last_completed_game_day"],
            "2026-11-16"
        );
        assert_eq!(
            store.fact("account.login", "new").unwrap().unwrap().value["observedAt"],
            12
        );
        assert_eq!(
            store.fact("account.history", "new").unwrap().unwrap().value[0]["profile"],
            "new"
        );
        assert!(store.fact("ledger.stage", &key).unwrap().is_none());
        assert!(store.fact("maintenance.clock", "old").unwrap().is_some());
        assert_eq!(
            store
                .fact("maintenance.operation", "archived")
                .unwrap()
                .unwrap()
                .value["profile"],
            "old"
        );
        let new_key = revision(br#"["new","event","1-7","normal"]"#);
        assert!(store.fact("ledger.stage", &new_key).unwrap().is_some());
        store
            .edit_profile(
                &path,
                &crate::config::workspace::Documents {
                    daemon: crate::config::workspace::DEFAULT_CONFIG.into(),
                    accounts: Default::default(),
                }
                .encode()
                .unwrap(),
                &revision(content.as_bytes()),
                "new",
                None,
            )
            .unwrap();
        assert!(
            store
                .logs(0, 10, Some("profile:new"))
                .unwrap()
                .entries
                .is_empty()
        );
        assert!(store.fact("account.login", "new").unwrap().is_none());
        assert!(store.facts("ledger.stage").unwrap().is_empty());
        assert!(store.facts("ledger.friend_visit").unwrap().is_empty());
        assert!(
            crate::config::Snapshot::load(&path)
                .unwrap()
                .config
                .profiles
                .is_empty()
        );
    }
    #[test]
    fn interrupted_edit_finishes_after_config_publish_and_aborts_before_publish() {
        for (publish, moved) in [(false, false), (true, false), (true, true)] {
            let (temp, path, mut store, old) = setup();
            let content = rename_account(&old, "old", "new");
            let auth = temp.path().join("auth");
            std::fs::create_dir(&auth).unwrap();
            std::fs::write(auth.join("old.json"), b"credential fixture").unwrap();
            store
                .put_fact("account.login", "old", None, json!({"profile":"old"}))
                .unwrap();
            set_config_edit(&store.db, Some(&json!({"path":path,"content":content,"expected":revision(old.as_bytes()),"old":"old","new":"new","move_credential":true}))).unwrap();
            if publish {
                crate::config::publish_source(&path, &content, Some(&revision(old.as_bytes())))
                    .unwrap();
            }
            if moved {
                std::fs::rename(auth.join("old.json"), auth.join("new.json")).unwrap();
            }
            drop(store);
            let store = Store::open_workspace(temp.path()).unwrap();
            assert_eq!(auth.join("old.json").exists(), !publish);
            assert_eq!(auth.join("new.json").exists(), publish);
            assert_eq!(
                store.fact("account.login", "new").unwrap().is_some(),
                publish
            );
            assert_eq!(
                store.fact("account.login", "old").unwrap().is_some(),
                !publish
            );
        }
    }
    #[test]
    fn rename_moves_the_credential_and_rejects_collisions_and_busy_files() {
        let (temp, path, mut store, old) = setup();
        let auth = temp.path().join("auth");
        std::fs::create_dir(&auth).unwrap();
        let source = auth.join("old.json");
        let target = auth.join("新账号.json");
        std::fs::write(&source, b"source").unwrap();
        std::fs::write(&target, b"target").unwrap();
        let raw = rename_account(&old, "old", "新账号");
        let expected = revision(old.as_bytes());
        let mut rename = || store.edit_profile(&path, &raw, &expected, "old", Some("新账号"));
        assert!(matches!(rename(), Err(Error::Conflict(_))));
        assert_eq!(std::fs::read(&target).unwrap(), b"target");
        std::fs::remove_file(&target).unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(auth.join("old.auth-lock"))
            .unwrap();
        fs2::FileExt::lock_exclusive(&lock).unwrap();
        assert!(matches!(rename(), Err(Error::Conflict(_))));
        assert_eq!(Snapshot::load(&path).unwrap().revision, expected);
        assert_eq!(std::fs::read(&source).unwrap(), b"source");
        drop(lock);
        rename().unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read(target).unwrap(), b"source");
    }
    #[test]
    fn credential_follows_a_case_only_rename() {
        let (temp, path, mut store, old) = setup();
        let auth = temp.path().join("auth");
        std::fs::create_dir(&auth).unwrap();
        std::fs::write(auth.join("old.json"), b"source").unwrap();
        let content = rename_account(&old, "old", "Old");
        store
            .edit_profile(
                &path,
                &content,
                &revision(old.as_bytes()),
                "old",
                Some("Old"),
            )
            .unwrap();
        assert_eq!(
            Snapshot::load(&path).unwrap().config.profiles[0].name,
            "Old"
        );
        let names: Vec<_> = std::fs::read_dir(&auth)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(names.iter().any(|name| name == "Old.json"));
        assert!(!names.iter().any(|name| name == "old.json"));
    }
    #[test]
    fn unfinished_work_blocks_edits_and_terminal_operation_identity_stays_immutable() {
        let (_temp, path, mut store, old) = setup();
        let config_revision = crate::config::revision(old.as_bytes());
        store
            .admit(
                "attempt",
                Request {
                    action: "execution.run".into(),
                    profile: Some("old".into()),
                    idempotency_key: "key".into(),
                    config_revision,
                    params: json!({}),
                    latest_start_at: None,
                },
                0,
            )
            .unwrap();
        let content = rename_account(&old, "old", "new");
        assert!(
            store
                .edit_profile(
                    &path,
                    &content,
                    &revision(old.as_bytes()),
                    "old",
                    Some("new")
                )
                .is_err()
        );
        assert_eq!(crate::config::Snapshot::load(&path).unwrap().content, old);
        store.cancel("attempt").unwrap();
        store
            .edit_profile(
                &path,
                &content,
                &revision(old.as_bytes()),
                "old",
                Some("new"),
            )
            .unwrap();
        assert_eq!(
            store
                .get("attempt")
                .unwrap()
                .unwrap()
                .request
                .profile
                .as_deref(),
            Some("old")
        );
    }
    #[test]
    fn stale_revision_and_destination_state_leave_configuration_and_facts_untouched() {
        let (_temp, path, mut store, old) = setup();
        let content = rename_account(&old, "old", "new");
        assert!(
            store
                .edit_profile(&path, &content, "stale", "old", Some("new"))
                .is_err()
        );
        store
            .put_fact("account.login", "new", None, json!({"profile":"new"}))
            .unwrap();
        assert!(
            store
                .edit_profile(
                    &path,
                    &content,
                    &revision(old.as_bytes()),
                    "old",
                    Some("new")
                )
                .is_err()
        );
        assert_eq!(crate::config::Snapshot::load(&path).unwrap().content, old);
    }
    #[test]
    fn long_profile_rename_and_delete_remain_queryable_despite_log_channel_length() {
        let old = "博".repeat(80);
        let new = "医".repeat(80);
        let (_temp, path, mut store, content) = setup_named(&old);
        store
            .append_log(&logs::LogRecord {
                timestamp: "2026-11-16T01:17:00Z".into(),
                level: "info".into(),
                channel: format!("profile:{old}"),
                message: "准备中".into(),
                stage: Some("preparation".into()),
            })
            .unwrap();
        let renamed = rename_account(&content, &old, &new);
        store
            .edit_profile(
                &path,
                &renamed,
                &revision(content.as_bytes()),
                &old,
                Some(&new),
            )
            .unwrap();
        assert_eq!(
            store
                .logs(0, 10, Some(&format!("profile:{new}")))
                .unwrap()
                .entries
                .len(),
            1
        );
        store
            .edit_profile(
                &path,
                &crate::config::workspace::Documents {
                    daemon: crate::config::workspace::DEFAULT_CONFIG.into(),
                    accounts: Default::default(),
                }
                .encode()
                .unwrap(),
                &revision(renamed.as_bytes()),
                &new,
                None,
            )
            .unwrap();
        assert!(
            store
                .logs(0, 10, Some(&format!("profile:{new}")))
                .unwrap()
                .entries
                .is_empty()
        );
    }
    #[test]
    fn account_deletion_purges_only_its_credentials_archives_inputs_and_queue_members() {
        for orphan in [false, true] {
            let (dir, path, mut store, content) = setup();
            let auth = dir.path().join("auth");
            let queue = dir.path().join("daily-inputs/queue-batch012");
            fs::create_dir_all(&auth).unwrap();
            for (id, owner, position) in [("own", "old", 0), ("other", "kept", 1)] {
                fs::write(auth.join(format!("{owner}.json")), owner).unwrap();
                let frozen = queue.join(position.to_string()).join("0.data");
                for file in [
                    &frozen,
                    &dir.path()
                        .join("operations")
                        .join(id)
                        .join("callback.jsonl"),
                    &dir.path().join("daily-inputs").join(id).join("0.data"),
                ] {
                    fs::create_dir_all(file.parent().unwrap()).unwrap();
                    fs::write(file, id).unwrap();
                }
                let req = Request {
                    action: "daily.run".into(),
                    profile: Some(owner.into()),
                    idempotency_key: id.into(),
                    config_revision: "revision".into(),
                    params: json!({}),
                    latest_start_at: None,
                };
                store.admit(id, req, 1).unwrap();
                store.finish(id,Status::Succeeded, Some(json!({"daily_archive":{
                    "queue":{"position":position},"definition":{"files":[{"path":frozen},{"path":auth.join("kept.json")}]}
                }})),None).unwrap();
                store
                    .put_fact("daily.history", id, None, json!({"operation_id":id}))
                    .unwrap();
            }
            let members = json!({"members":[{"profile":"old","operation_id":"own"},{"profile":"kept","operation_id":"other"}]});
            store
                .admit(
                    "batch",
                    Request {
                        action: "queue.run".into(),
                        profile: None,
                        idempotency_key: "batch".into(),
                        config_revision: "revision".into(),
                        params: json!({}),
                        latest_start_at: None,
                    },
                    1,
                )
                .unwrap();
            store
                .finish("batch", Status::Succeeded, Some(members.clone()), None)
                .unwrap();
            store.event("queue", members).unwrap();
            let renamed = rename_account(&content, "old", "renamed");
            let snapshot = store
                .edit_profile(
                    &path,
                    &renamed,
                    &revision(content.as_bytes()),
                    "old",
                    Some("renamed"),
                )
                .unwrap();
            assert!(auth.join("renamed.json").is_file());
            assert!(dir.path().join("operations/own/callback.jsonl").is_file());
            assert_eq!(
                store
                    .get("own")
                    .unwrap()
                    .unwrap()
                    .request
                    .profile
                    .as_deref(),
                Some("old")
            );
            assert!(!store.orphan_profiles(&snapshot).unwrap().contains("old"));
            let mut docs = crate::config::workspace::Documents::decode(&renamed).unwrap();
            docs.accounts.clear();
            let removed = docs.encode().unwrap();
            if orphan {
                crate::config::publish_source(&path, &removed, Some(&snapshot.revision)).unwrap();
            }
            let expected = Snapshot::load(&path).unwrap().revision;
            store
                .edit_profile(&path, &removed, &expected, "renamed", None)
                .unwrap();
            drop(store);
            let store = Store::open_workspace(dir.path()).unwrap();
            assert!(!auth.join("renamed.json").exists());
            assert_eq!(fs::read(auth.join("kept.json")).unwrap(), b"kept");
            assert!(!dir.path().join("operations/own").exists());
            assert!(!dir.path().join("daily-inputs/own").exists());
            assert!(!queue.join("0").exists());
            for file in [
                queue.join("1/0.data"),
                dir.path().join("operations/other/callback.jsonl"),
                dir.path().join("daily-inputs/other/0.data"),
            ] {
                assert_eq!(fs::read(file).unwrap(), b"other");
            }
            assert!(store.find("own").unwrap().is_none());
            assert!(store.get("other").unwrap().is_some());
            assert!(store.fact("daily.history", "own").unwrap().is_none());
            assert!(store.fact("operation.clock", "own").unwrap().is_none());
            assert!(store.fact("daily.history", "other").unwrap().is_some());
            let members = json!([{"profile":"kept","operation_id":"other"}]);
            assert_eq!(
                store.get("batch").unwrap().unwrap().result.unwrap()["members"],
                members
            );
            let events = store.events(0, 100).unwrap();
            assert_eq!(
                events.iter().find(|e| e.kind == "queue").unwrap().data["members"],
                members
            );
            assert!(!events.iter().any(|e| e.data["operation_id"] == "own"));
            assert!(
                !store
                    .orphan_profiles(&Snapshot::load(&path).unwrap())
                    .unwrap()
                    .contains("renamed")
            );
        }
    }

    #[test]
    fn interrupted_deletion_rechecks_its_saved_file_list_and_keeps_other_accounts() {
        let (dir, path, mut store, content) = setup();
        let auth = dir.path().join("auth");
        fs::create_dir_all(&auth).unwrap();
        fs::write(auth.join("old.json"), "credentials").unwrap();
        let proof = dir.path().join("operations/attempt/callback.jsonl");
        fs::create_dir_all(proof.parent().unwrap()).unwrap();
        fs::write(&proof, "evidence").unwrap();
        store
            .admit(
                "attempt",
                Request {
                    action: "daily.attempt".into(),
                    profile: Some("old".into()),
                    idempotency_key: "attempt".into(),
                    config_revision: "revision".into(),
                    params: json!({}),
                    latest_start_at: None,
                },
                1,
            )
            .unwrap();
        store.cancel("attempt").unwrap();
        store
            .append_log(&logs::LogRecord {
                timestamp: "2026-11-16T01:17:00Z".into(),
                level: "info".into(),
                channel: "profile:old".into(),
                message: "记录".into(),
                stage: None,
            })
            .unwrap();
        let mut docs = crate::config::workspace::Documents::decode(&content).unwrap();
        docs.accounts.clear();
        store
            .db
            .execute_batch(
                "CREATE TEMP TRIGGER reject_log_update BEFORE UPDATE ON logs
                 BEGIN SELECT RAISE(ABORT, 'injected log failure'); END;
             CREATE TEMP TRIGGER reject_log_delete BEFORE DELETE ON logs
                 BEGIN SELECT RAISE(ABORT, 'injected log failure'); END;",
            )
            .unwrap();
        assert!(
            store
                .edit_profile(
                    &path,
                    &docs.encode().unwrap(),
                    &revision(content.as_bytes()),
                    "old",
                    None
                )
                .is_err()
        );
        assert!(!proof.exists() && !auth.join("old.json").exists());
        assert!(store.get("attempt").unwrap().is_some());
        assert!(store.config_edit().unwrap().is_some());
        drop(store);
        let store = Store::open_workspace(dir.path()).unwrap();
        assert!(store.config_edit().unwrap().is_none());
        assert!(store.get("attempt").unwrap().is_none());
        assert!(
            store
                .orphan_profiles(&Snapshot::load(&path).unwrap())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn failed_log_edit_is_resumed_with_the_account_state() {
        for new in [None, Some("new")] {
            let (_temp, path, mut store, content) = setup();
            store
                .append_log(&logs::LogRecord {
                    timestamp: "2026-11-16T01:17:00Z".into(),
                    level: "info".into(),
                    channel: "profile:old".into(),
                    message: "记录".into(),
                    stage: None,
                })
                .unwrap();
            store
                .put_fact("account.login", "old", None, json!({"profile":"old"}))
                .unwrap();
            let mut docs = crate::config::workspace::Documents::decode(&content).unwrap();
            docs.accounts.clear();
            let next = new.map_or_else(
                || docs.encode().unwrap(),
                |name| rename_account(&content, "old", name),
            );
            store
                .db
                .execute_batch(
                    "CREATE TEMP TRIGGER reject_log_update BEFORE UPDATE ON logs
                 BEGIN SELECT RAISE(ABORT, 'injected log failure'); END;
             CREATE TEMP TRIGGER reject_log_delete BEFORE DELETE ON logs
                 BEGIN SELECT RAISE(ABORT, 'injected log failure'); END;",
                )
                .unwrap();
            assert!(
                store
                    .edit_profile(&path, &next, &revision(content.as_bytes()), "old", new)
                    .is_err()
            );
            assert!(store.config_edit().unwrap().is_some());
            assert!(store.fact("account.login", "old").unwrap().is_some());
            assert!(store.fact("account.login", "new").unwrap().is_none());
            assert_eq!(
                store
                    .logs(0, 10, Some("profile:old"))
                    .unwrap()
                    .entries
                    .len(),
                1
            );
            store
                .db
                .execute_batch("DROP TRIGGER reject_log_update; DROP TRIGGER reject_log_delete")
                .unwrap();
            store.recover_config_edit().unwrap();
            assert!(store.fact("account.login", "old").unwrap().is_none());
            assert!(
                store
                    .logs(0, 10, Some("profile:old"))
                    .unwrap()
                    .entries
                    .is_empty()
            );
            assert_eq!(
                store
                    .logs(0, 10, Some("profile:new"))
                    .unwrap()
                    .entries
                    .len(),
                usize::from(new.is_some())
            );
        }
    }
}
