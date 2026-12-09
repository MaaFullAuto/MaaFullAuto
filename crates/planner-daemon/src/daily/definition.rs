//! Build daily definitions and freeze their external inputs.
use super::model::{DailyRound, Definition, FrozenFile, Occurrence, Phase, Source};
use super::storage::identity;
use crate::Result;
use planner_core::config::workspace::{Account, Documents, Scheme};
use planner_core::config::{Schedule, Snapshot};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub(crate) fn bound_profile(
    snapshot: &Snapshot,
    name: &str,
    emulator: Option<&str>,
) -> Option<planner_core::config::Profile> {
    let mut profile = snapshot
        .config
        .profiles
        .iter()
        .find(|p| p.name == name)?
        .clone();
    if let Some(name) = emulator {
        profile.emulator_name = Some(name.to_owned());
    }
    profile.emulator_peers = snapshot
        .config
        .emulator_accounts(profile.emulator_name())
        .filter(|other| other.name != name)
        .map(|other| other.name.clone())
        .collect();
    Some(profile)
}
pub(super) fn new_occurrence(
    schedule: &Schedule,
    profile: &str,
    revision: &str,
    due: i64,
    expires_at: i64,
) -> Occurrence {
    Occurrence {
        id: identity(&schedule.id, profile, due),
        schedule_id: schedule.id.clone(),
        profile: profile.into(),
        revision: revision.into(),
        source: Source::Periodic,
        scheduled_at: due,
        due_at: due,
        expires_at,
        state_version: 0,
        phase: Phase::Pending,
        preemptible: false,
        queue_order: None,
        yielded_to_schedule: None,
        override_id: None,
        round: DailyRound::Full,
        queue: None,
        definition: Definition {
            profile: None,
            inline_id: None,
            schedule: schedule.clone(),
            files: Vec::new(),
            frozen: false,
        },
        operation_id: None,
        attempt_id: None,
        retry_number: 0,
        selected_ids: Vec::new(),
        commerce_resume: Default::default(),
        cleared_this_run: Default::default(),
        audit: None,
        prepared_rosters: BTreeMap::new(),
        repair_resume: None,
        after_audit: None,
        configured_ids: ordered_ids(schedule),
        business_manifest: Vec::new(),
        activity_scope: None,
        diagnostics: Vec::new(),
        business: Vec::new(),
        reason: None,
        retry_of: None,
        created_at: None,
        started_at: None,
        finished_at: None,
        attempts: Vec::new(),
    }
}
impl Definition {
    pub(crate) fn scheme_name(&self) -> Option<&str> {
        self.inline_id
            .as_deref()
            .or_else(|| {
                self.schedule
                    .timetable
                    .as_ref()
                    .map(|entry| entry.scheme.as_str())
            })
            .or_else(|| self.schedule.id.split_once("--").map(|(_, scheme)| scheme))
    }

    pub(super) fn input_paths(&self) -> BTreeSet<PathBuf> {
        self.schedule
            .tasks
            .iter()
            .filter(|task| task.enabled)
            .flat_map(|task| task.file.iter().chain(task.files.values()).cloned())
            .collect()
    }
    pub(crate) fn infrast_plan_only(&self, path: &Path) -> bool {
        let tasks = || self.schedule.tasks.iter().filter(|task| task.enabled);
        let uses_plan = |task: &planner_core::config::Task| {
            task.file
                .iter()
                .chain(task.files.values())
                .any(|p| p == path)
        };
        tasks().any(|task| task.task_type == "Infrast" && uses_plan(task))
            && !tasks().any(|task| task.task_type != "Infrast" && uses_plan(task))
    }
}
pub fn freeze(definition: &mut Definition, directory: &Path) -> Result<()> {
    if definition.frozen {
        let mut total = 0;
        for file in &definition.files {
            let bytes = bounded_file(&file.path, &mut total)?;
            if planner_core::config::revision(&bytes) != file.sha256 {
                return Err("frozen daily file changed".into());
            }
        }
        return Ok(());
    }
    let paths = definition.input_paths();
    fs::create_dir_all(directory)?;
    let mut total = 0_usize;
    let mut published = Vec::new();
    let result = (|| -> Result<()> {
        for (index, path) in paths.into_iter().enumerate() {
            let bytes = match bounded_file(&path, &mut total) {
                Ok(bytes) => bytes,
                Err(_) if definition.infrast_plan_only(&path) => continue,
                Err(error) => return Err(error),
            };
            let destination = directory.join(format!("{index}.data"));
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&destination)?;
            published.push(destination.clone());
            file.write_all(&bytes)?;
            file.sync_all()?;
            definition.files.push(FrozenFile {
                original: path,
                path: destination,
                sha256: planner_core::config::revision(&bytes),
            });
        }
        Ok(())
    })();
    if result.is_err() {
        for path in published {
            let _ = fs::remove_file(path);
        }
        definition.files.clear();
    }
    result?;
    definition.frozen = true;
    Ok(())
}
fn bounded_file(path: &Path, total: &mut usize) -> Result<Vec<u8>> {
    planner_runtime::cache::reject_reparse(path)?;
    let limit = (64 * 1024 * 1024_usize)
        .saturating_sub(*total)
        .min(16 * 1024 * 1024);
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err("daily files exceed admission budget".into());
    }
    *total += bytes.len();
    Ok(bytes)
}
pub(super) fn inline(
    snapshot: &Snapshot,
    path: &Path,
    profile: &str,
    scheme: Scheme,
    id: &str,
) -> Result<Schedule> {
    let mut documents = Documents::decode(&snapshot.content)?;
    let raw = documents.accounts.get(profile).ok_or("profile missing")?;
    let mut account: Account = toml::from_str(raw.trim_start_matches('\u{feff}'))?;
    account.schemes = vec![scheme];
    documents.accounts = [(profile.to_owned(), toml::to_string(&account)?)].into();
    documents.set_planning(&Default::default())?;
    let compiled = Snapshot::from_documents(&documents, path)?;
    let mut schedule = compiled
        .config
        .schedules
        .into_iter()
        .next()
        .ok_or("inline schedule missing")?;
    schedule.id = format!("temporary-{id}");
    Ok(schedule)
}

pub fn ordered_ids(schedule: &Schedule) -> Vec<String> {
    (0..schedule.tasks.len())
        .map(|i| format!("task:{i}"))
        .collect()
}
