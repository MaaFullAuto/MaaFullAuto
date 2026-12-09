//! Maintenance shares the actor's admission, durable facts and occupancy map.
use super::execution::same_mumu_root;
use super::job::{Job, JobKind};
use super::{Actor, Message};
use crate::protocol::{ApiError, Code, Reply};
use crate::runtime::Binding;
use crate::{Result, daily, random_id};
use planner_core::config::Snapshot;
use planner_core::state::{Operation, Request as StoredRequest, Status, Store};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::core::TransportOutcome;
use planner_runtime::snapshots::SnapshotStore;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

use crate::maintenance as m;
use planner_core::state::{FactChange, OperationChange};
use planner_runtime::{
    apk::ApkInfo,
    game_update::{InstallNotice, UnitStatus, UpdateExclusions},
    snapshots::Pin,
    worker::ProcessIdentity,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Fact {
    request: m::Request,
    admission: m::Admission,
    root: PathBuf,
    cache: PathBuf,
    snapshot_roots: Vec<PathBuf>,
    mumu_root: Option<PathBuf>,
    dependencies: Vec<m::Dependency>,
    asset_dependencies: Vec<crate::runtime::AssetDependency>,
    installs: BTreeMap<String, InstallNotice>,
    // Recorded only when the batch report was durably consumed.
    #[serde(default)]
    unresolved_installs: Option<Vec<String>>,
    readiness: BTreeMap<u32, m::ReadinessNotice>,
    identities: BTreeMap<u32, ProcessIdentity>,
}
impl Fact {
    fn owns_in_recovery(&self, profile: &str) -> bool {
        if !matches!(self.request, m::Request::GameUpdate) {
            return true;
        }
        self.unresolved_installs.as_ref().map_or_else(
            || {
                self.installs.contains_key(profile)
                    || self
                        .readiness
                        .values()
                        .any(|notice| notice.profile == profile)
            },
            |profiles| profiles.iter().any(|name| name == profile),
        )
    }
    fn recover_batch_ownership(&mut self, operation: &Operation) {
        if !matches!(self.request, m::Request::GameUpdate) || self.unresolved_installs.is_some() {
            return;
        }
        let Some(result) = &operation.result else {
            return;
        };
        let Ok(report) = serde_json::from_value::<m::GameReport>(result["report"].clone()) else {
            return;
        };
        if !report
            .units
            .iter()
            .map(|unit| &unit.apk.profile)
            .eq(self.admission.profiles.iter())
        {
            return;
        }
        let mut unresolved: Vec<_> = report
            .units
            .into_iter()
            .filter(|unit| unit.apk.status == UnitStatus::RecoveryRequired)
            .map(|unit| unit.apk.profile)
            .collect();
        for (ordinal, notice) in &self.readiness {
            if self.identities.get(ordinal).is_some_and(|identity| {
                !matches!(
                    crate::security::process_alive(identity.pid, &identity.created_at),
                    Ok(false)
                )
            }) {
                unresolved.push(notice.profile.clone());
            }
        }
        self.unresolved_installs = Some(unresolved);
    }
    fn held_indices(&self, recovery: bool) -> impl Iterator<Item = u32> + '_ {
        self.installs
            .values()
            .filter(move |notice| !recovery || self.owns_in_recovery(&notice.profile))
            .map(|notice| notice.instance_index)
            .chain(
                self.readiness
                    .values()
                    .filter(move |notice| !recovery || self.owns_in_recovery(&notice.profile))
                    .filter_map(|notice| {
                        notice.spec.transport.mumu_session().map(|(_, index)| index)
                    }),
            )
    }
}
pub(super) struct Ownership {
    fact: Fact,
    _pins: Vec<Pin>,
    _asset_pins: Vec<planner_assets::SnapshotPin>,
}
#[derive(Debug, Clone)]
pub enum Barrier {
    Begin,
    Install(InstallNotice),
    Readiness(m::ReadinessNotice),
    Admit(m::ReadinessNotice),
}
struct BoundBarriers {
    id: String,
    sender: SyncSender<Message>,
    cancel: Arc<Cancellation>,
}
impl BoundBarriers {
    fn call(&self, request: Barrier) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err("maintenance cancelled before barrier".into());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.sender
            .try_send(Message::MaintenanceBarrier(
                self.id.clone(),
                Box::new(request),
                deadline,
                tx,
            ))
            .map_err(|_| "maintenance actor queue unavailable")?;
        crossbeam_channel::select_biased! {
            recv(self.cancel.signal()) -> _ => Err("maintenance cancelled while awaiting barrier".into()),
            recv(rx) -> response => match response {
                Ok(true) => Ok(()),
                Ok(false) => Err("actor rejected maintenance barrier".into()),
                Err(_) => Err("maintenance actor disconnected".into()),
            },
            default(deadline.saturating_duration_since(Instant::now())) => Err("maintenance barrier timed out".into()),
        }
    }
}
impl m::Barriers for BoundBarriers {
    fn before_install(&self, notice: &InstallNotice) -> Result<()> {
        self.call(Barrier::Install(notice.clone()))
    }
    fn before_readiness(&self, notice: &m::ReadinessNotice) -> Result<()> {
        self.call(Barrier::Readiness(notice.clone()))
    }
    fn before_worker_admission(&self, notice: &m::ReadinessNotice) -> Result<()> {
        self.call(Barrier::Admit(notice.clone()))
    }
}
pub(super) fn change(
    store: &Store,
    namespace: &str,
    key: &str,
    value: Option<Value>,
) -> Result<FactChange> {
    Ok(FactChange {
        namespace: namespace.into(),
        key: key.into(),
        expected: store.fact(namespace, key)?.map(|fact| fact.version),
        value,
    })
}
fn target_valid(target: &ApkInfo) -> bool {
    target.package == planner_runtime::game_update::PACKAGE
        && target.version_code > 0
        && !target.version_name.is_empty()
        && target.version_name.len() <= 128
}
impl Actor {
    pub(super) fn restore_maintenance(&mut self) -> Result<()> {
        for operation in self.store.current()? {
            if operation.status.terminal() {
                continue;
            }
            let Some(fact) = self.store.fact("maintenance.operation", &operation.id)? else {
                continue;
            };
            let mut fact: Fact = serde_json::from_value(fact.value)?;
            fact.recover_batch_ownership(&operation);
            if matches!(fact.request, m::Request::GameResources { .. })
                && fact.identities.values().all(|identity| {
                    matches!(
                        crate::security::process_alive(identity.pid, &identity.created_at),
                        Ok(false)
                    )
                })
            {
                let expected = operation.status;
                let mut operation = operation;
                operation.status = Status::Failed;
                operation.result = Some(json!({"binding":fact}));
                operation.error = Some("daemon stopped during game resource download".into());
                self.store.commit_control(
                    &[],
                    &[OperationChange {
                        operation,
                        expected: Some(expected),
                        at: self.runtime.now(),
                    }],
                    &[],
                )?;
                continue;
            }
            let pins = fact
                .dependencies
                .iter()
                .filter_map(|dependency| {
                    SnapshotStore::new(&dependency.root)
                        .and_then(|store| store.pin(&dependency.id))
                        .ok()
                })
                .collect();
            let asset_pins = fact
                .asset_dependencies
                .iter()
                .filter_map(|dependency| {
                    planner_assets::prepare::pin(
                        &dependency.cache,
                        &dependency.id,
                        dependency.budget,
                    )
                    .ok()
                })
                .collect();
            let root = fact.root.clone();
            let kind = JobKind::Maintenance(Box::new(Ownership {
                fact,
                _pins: pins,
                _asset_pins: asset_pins,
            }));
            self.jobs
                .insert(operation.id, Job::recovering(root, kind, None));
        }
        self.update_maintenance_gate();
        Ok(())
    }
    fn update_maintenance_gate(&mut self) {
        self.maintenance = self.jobs.values().any(|job| {
            job.kind
                .maintenance()
                .is_some_and(|state| state.fact.admission.exclusive_resources)
        });
    }
    pub(super) fn resource_pending(&self, profile: &str) -> planner_core::Result<bool> {
        self.resource_pending_on(profile, None)
    }

    pub(super) fn resource_pending_on(
        &self,
        profile: &str,
        emulator: Option<&str>,
    ) -> planner_core::Result<bool> {
        if self.store.fact("game.resource.pending", profile)?.is_some() {
            return Ok(true);
        }
        if let Some(snapshot) = &self.snapshot
            && let Some(owner) = snapshot.config.profiles.iter().find(|p| p.name == profile)
        {
            for peer in snapshot.config.profiles.iter().filter(|p| {
                p.name != profile
                    && emulator.map_or_else(
                        || {
                            snapshot
                                .config
                                .devices_for(owner)
                                .any(|name| snapshot.config.uses_emulator(p, name))
                        },
                        |name| snapshot.config.uses_emulator(p, name),
                    )
            }) {
                if self
                    .store
                    .fact("game.resource.pending", &peer.name)?
                    .is_some()
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    pub(super) fn maintenance_conflict(
        &self,
        profiles: &[String],
        names: &[String],
        exclusive: bool,
    ) -> bool {
        self.jobs.iter().any(|(id, job)| {
            if exclusive {
                return true;
            }
            if let Some(state) = job.kind.maintenance() {
                let fact = &state.fact;
                return fact.admission.exclusive_resources
                    || fact
                        .admission
                        .profiles
                        .iter()
                        .zip(&fact.admission.emulator_names)
                        .filter(|(profile, _)| {
                            !job.is_recovering() || fact.owns_in_recovery(profile)
                        })
                        .any(|(profile, name)| profiles.contains(profile) || names.contains(name));
            }
            if matches!(job.kind, JobKind::AccountObservation) {
                return false;
            }
            self.store
                .fact("execution", id)
                .ok()
                .flatten()
                .and_then(|fact| serde_json::from_value::<Binding>(fact.value).ok())
                .is_none_or(|binding| {
                    job.is_recovering() && binding.spec.is_none()
                        || profiles.contains(&binding.profile)
                        || names.contains(&planner_runtime::mumu::name_key(&binding.emulator_name))
                })
        })
    }
    pub(super) fn observed_collision(
        &self,
        id: &str,
        spec: &planner_runtime::core::RunSpec,
    ) -> bool {
        if self
            .jobs
            .iter()
            .filter(|(other, _)| other.as_str() != id)
            .any(|(_, job)| {
                job.prepared
                    .as_ref()
                    .and_then(|prepared| prepared.binding.spec.as_ref())
                    .is_some_and(|other| spec.same_device(other))
            })
        {
            return true;
        }
        if let Some((root, index)) = spec.transport.mumu_session() {
            return self.observed_index_collision(id, root, index);
        }
        false
    }
    fn observed_index_collision(&self, id: &str, root: &Path, index: u32) -> bool {
        let same_root = |other: &Path| same_mumu_root(root, other);
        self.jobs
            .iter()
            .filter(|(other, _)| other.as_str() != id)
            .any(|(_, job)| {
                if job
                    .prepared
                    .as_ref()
                    .and_then(|prepared| prepared.binding.spec.as_ref())
                    .is_some_and(|other| {
                        other
                            .transport
                            .mumu_session()
                            .is_some_and(|(other_root, other_index)| {
                                other_index == index && same_root(other_root)
                            })
                    })
                {
                    return true;
                }
                job.kind.maintenance().is_some_and(|state| {
                    state.fact.mumu_root.as_deref().is_some_and(same_root)
                        && state
                            .fact
                            .held_indices(job.is_recovering())
                            .any(|held| held == index)
                })
            })
    }
    fn apk_exclusions(
        &self,
        admission: &m::Admission,
        mumu_root: Option<&Path>,
    ) -> Result<UpdateExclusions> {
        let mut exclusions = UpdateExclusions::default();
        for (profile, name) in admission.profiles.iter().zip(&admission.emulator_names) {
            if self.maintenance_conflict(
                std::slice::from_ref(profile),
                std::slice::from_ref(name),
                false,
            ) {
                exclusions.profiles.insert(profile.clone());
            }
        }
        for (id, job) in &self.jobs {
            if let Some(state) = job.kind.maintenance() {
                if state.fact.mumu_root.as_deref() == mumu_root {
                    exclusions
                        .indices
                        .extend(state.fact.held_indices(job.is_recovering()));
                }
            } else if let Some(binding) = self.store.fact("execution", id)? {
                let binding: Binding = serde_json::from_value(binding.value)?;
                if let Some(spec) = binding.spec
                    && let Some((root, index)) = spec.transport.mumu_session()
                    && root.canonicalize().ok().as_deref() == mumu_root
                {
                    exclusions.indices.insert(index);
                }
            }
        }
        Ok(exclusions)
    }
    fn protection(&self, config: &Snapshot) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let mut paths = vec![
            self.options.state_dir.clone(),
            self.options.config.clone(),
            config.config.skland.auth_dir.clone(),
        ];
        let mut roots = vec![config.config.maa_core.directory.join("snapshots")];
        for (_, fact) in self.store.facts("execution")? {
            let binding: Binding = serde_json::from_value(fact.value)?;
            for dependency in binding.dependencies {
                paths.push(dependency.root.join(&dependency.id));
                roots.push(dependency.root);
            }
            for dependency in binding.asset_dependencies {
                paths.push(
                    dependency
                        .cache
                        .join("activity-assets/snapshots")
                        .join(dependency.id),
                );
            }
        }
        for (_, fact) in self.store.facts("maintenance.operation")? {
            let fact: Fact = serde_json::from_value(fact.value)?;
            for dependency in fact.dependencies {
                paths.push(dependency.root.join(&dependency.id));
                roots.push(dependency.root);
            }
            for dependency in fact.asset_dependencies {
                paths.push(
                    dependency
                        .cache
                        .join("activity-assets/snapshots")
                        .join(dependency.id),
                );
            }
        }
        paths.sort();
        paths.dedup();
        roots.sort();
        roots.dedup();
        Ok((paths, roots))
    }
    pub(super) fn schedule_game_resources(&mut self, now: i64) -> Result<()> {
        if self.draining || self.snapshot.is_none() || self.maintenance_backend.is_none() {
            return Ok(());
        }
        for (profile, fact) in self.store.facts("game.resource.pending")? {
            if fact.value["retry_at"].as_i64().is_some_and(|at| at > now) {
                continue;
            }
            let Ok(target) = serde_json::from_value::<ApkInfo>(fact.value["target"].clone()) else {
                continue;
            };
            let Some(instance_index) = fact.value["instance_index"]
                .as_u64()
                .and_then(|index| u32::try_from(index).ok())
            else {
                continue;
            };
            // A new attempt gets a new operation ID so its callbacks cannot match a prior attempt.
            let _ = self.maintenance_submit(
                "game.resources",
                json!({"idempotency_key":random_id(),"profile":profile}),
                m::Request::GameResources {
                    profile,
                    target,
                    instance_index,
                },
                None,
            );
        }
        Ok(())
    }
    pub(super) fn maintenance_request(&mut self, method: &str, params: Value) -> Reply {
        let mut arguments = params.clone();
        arguments.as_object_mut().unwrap().remove("idempotency_key");
        let request = m::Request::from_method(method, arguments)
            .map_err(|_| ApiError::new(Code::InvalidRequest, "invalid maintenance parameters"))?;
        self.maintenance_submit(method, params, request, None)
    }
    pub(super) fn maintenance_submit(
        &mut self,
        method: &str,
        params: Value,
        request: m::Request,
        automatic: Option<(&str, Value)>,
    ) -> Reply {
        if let Some(ack) = daily::ack_if_known(&self.store, method, &params)? {
            return Ok(ack);
        }
        let backend = self
            .maintenance_backend
            .clone()
            .ok_or_else(|| ApiError::new(Code::Unavailable, "maintenance backend unavailable"))?;
        if self.draining {
            return Err(ApiError::new(Code::Unavailable, "daemon is draining"));
        }
        if self
            .jobs
            .values()
            .filter(|job| !job.is_recovering())
            .count()
            >= 4
        {
            return Err(ApiError::new(Code::Busy, "maintenance concurrency limit"));
        }
        let key = params["idempotency_key"]
            .as_str()
            .ok_or_else(|| ApiError::new(Code::InvalidRequest, "idempotency key required"))?
            .to_owned();
        let mut config = self.config()?.clone();
        let admission = request
            .admission(&config)
            .map_err(|_| ApiError::new(Code::InvalidRequest, "invalid maintenance admission"))?;
        let apk_batch = matches!(request, m::Request::GameUpdate);
        let occupied = if apk_batch {
            self.jobs.values().any(|job| !job.is_recovering())
                || self.maintenance_conflict(&[], &[], false)
        } else {
            self.maintenance_conflict(
                &admission.profiles,
                &admission.emulator_names,
                admission.exclusive_resources,
            )
        };
        if occupied
            || admission.exclusive_resources
                && (self
                    .store
                    .current()?
                    .iter()
                    .any(|operation| operation.status == Status::RecoveryRequired)
                    || !self.store.facts("game.resource.pending")?.is_empty())
        {
            return Err(ApiError::new(
                Code::Conflict,
                "maintenance resources or emulator are occupied",
            ));
        }
        let active_operation_ids = if matches!(request, m::Request::CacheClean) {
            let job_ids: std::collections::BTreeSet<String> = self.jobs.keys().cloned().collect();
            crate::retention::collect_active_ids(&self.store, &job_ids).map_err(|_| {
                ApiError::new(
                    Code::InternalError,
                    "active operation ids unavailable for cleanup",
                )
            })?
        } else {
            std::collections::BTreeSet::new()
        };
        let mumu_root = if admission.profiles.is_empty() {
            None
        } else {
            Some(
                planner_runtime::mumu::locate_root(config.config.mumu.path.as_deref())
                    .and_then(|root| Ok(root.canonicalize()?))
                    .map_err(|_| {
                        ApiError::new(
                            Code::Unavailable,
                            "MuMu installation cannot be uniquely located",
                        )
                    })?,
            )
        };
        if let Some(root) = &mumu_root {
            config.config.mumu.path = Some(root.clone());
        }
        let resource_attempt = if let m::Request::GameResources {
            profile,
            target,
            instance_index,
        } = &request
        {
            let Some(pending) = self.store.fact("game.resource.pending", profile)? else {
                return Err(ApiError::new(
                    Code::Conflict,
                    "game resource download is no longer pending",
                ));
            };
            let mut value = pending.value;
            if !target_valid(target)
                || value["target"] != json!(target)
                || value["instance_index"] != *instance_index
                || !value["mumu_root"].is_null() && value["mumu_root"] != json!(mumu_root)
            {
                return Err(ApiError::new(
                    Code::Conflict,
                    "game resource target or MuMu binding changed",
                ));
            }
            value["retry_at"] = json!(self.runtime.now().saturating_add(300));
            Some(FactChange {
                namespace: "game.resource.pending".into(),
                key: profile.clone(),
                expected: Some(pending.version),
                value: Some(value),
            })
        } else {
            None
        };
        let (paths, roots) = self.protection(&config).map_err(|_| {
            ApiError::new(Code::InternalError, "resource protection facts unavailable")
        })?;
        let id = random_id();
        let root = crate::retention::work_root(&self.options.state_dir, &id);
        fs::create_dir_all(&root).map_err(|_| {
            ApiError::new(
                Code::InternalError,
                "private maintenance directory unavailable",
            )
        })?;
        let fact = Fact {
            request: request.clone(),
            admission,
            root: root.clone(),
            cache: config.config.maa_core.directory.join("cache"),
            snapshot_roots: roots.clone(),
            mumu_root,
            dependencies: Vec::new(),
            asset_dependencies: Vec::new(),
            installs: BTreeMap::new(),
            unresolved_installs: None,
            readiness: BTreeMap::new(),
            identities: BTreeMap::new(),
        };
        let apk_exclusions = if apk_batch {
            self.apk_exclusions(&fact.admission, fact.mumu_root.as_deref())
                .map_err(|_| {
                    ApiError::new(Code::InternalError, "APK target occupancy unavailable")
                })?
        } else {
            UpdateExclusions::default()
        };
        let context = m::Context {
            operation_id: id.clone(),
            operation_root: root.clone(),
            workspace_dir: Some(self.options.state_dir.clone()),
            active_operation_ids,
            cache_directory: fact.cache.clone(),
            snapshot_roots: roots,
            protection_paths: paths,
            apk_exclusions,
        };
        let operation = Operation {
            id: id.clone(),
            request: StoredRequest {
                action: method.into(),
                profile: match &request {
                    m::Request::GameResources { profile, .. } => Some(profile.clone()),
                    _ => None,
                },
                idempotency_key: key,
                config_revision: config.revision.clone(),
                params,
                latest_start_at: None,
            },
            status: Status::Preparing,
            cancel_requested: false,
            result: None,
            error: None,
        };
        let mut facts = vec![
            change(
                &self.store,
                "maintenance.operation",
                &id,
                Some(json!(&fact)),
            )
            .map_err(|_| ApiError::new(Code::InternalError, "maintenance state unavailable"))?,
        ];
        facts.extend(resource_attempt);
        if let Some((key, mut value)) = automatic {
            value["operation_id"] = json!(&id);
            value["pending_at"] = Value::Null;
            facts.push(
                change(&self.store, "maintenance.clock", key, Some(value)).map_err(|_| {
                    ApiError::new(
                        Code::InternalError,
                        "automatic maintenance state unavailable",
                    )
                })?,
            );
        }
        self.store.commit_control(
            &facts,
            &[OperationChange {
                operation,
                expected: None,
                at: self.runtime.now(),
            }],
            &[],
        )?;
        let kind = JobKind::Maintenance(Box::new(Ownership {
            fact,
            _pins: Vec::new(),
            _asset_pins: Vec::new(),
        }));
        let job = Job::preparing(root, kind);
        let cancel = job.cancel.clone();
        self.jobs.insert(id.clone(), job);
        self.update_maintenance_gate();
        let barriers = BoundBarriers {
            id: id.clone(),
            sender: self.sender.clone(),
            cancel: cancel.clone(),
        };
        let sender = self.sender.clone();
        let execution_id = id.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                barriers.call(Barrier::Begin)?;
                let log_sender = sender.clone();
                backend.execute_logged(
                    &request,
                    &config,
                    &context,
                    &cancel,
                    &barriers,
                    &move |record| {
                        let _ = log_sender.send(Message::Log(record));
                    },
                )
            }))
            .unwrap_or_else(|_| Err("maintenance thread panicked".into()))
            .map_err(|_| "maintenance execution failed".to_owned());
            let _ = sender.send(Message::MaintenanceDone(execution_id, Box::new(result)));
        });
        Ok(json!({"operation_id":id,"accepted":true}))
    }
    pub(super) fn maintenance_barrier(&mut self, id: &str, request: Barrier) -> Result<()> {
        let admitting = matches!(&request, Barrier::Admit(_));
        let job = self
            .jobs
            .get(id)
            .ok_or("maintenance operation not active")?;
        let state = job
            .kind
            .maintenance()
            .ok_or("maintenance ownership missing")?;
        let mut fact = state.fact.clone();
        let mut operation = self.store.get(id)?.ok_or("maintenance operation missing")?;
        if job.is_recovering()
            || job.cancel.is_cancelled()
            || operation.cancel_requested
            || !matches!(operation.status, Status::Preparing | Status::Running)
        {
            return Err("maintenance operation cannot admit new action".into());
        }
        let expected = operation.status;
        let mut changes = Vec::new();
        match request {
            Barrier::Begin => {
                operation.status = Status::Running;
            }
            Barrier::Install(notice) => {
                if !fact.admission.install_barrier_required
                    || !fact.admission.profiles.contains(&notice.profile)
                    || !target_valid(&notice.target)
                {
                    return Err("install barrier is outside admitted targets".into());
                }
                if self.observed_index_collision(
                    id,
                    fact.mumu_root.as_deref().ok_or("install root missing")?,
                    notice.instance_index,
                ) {
                    return Err("observed install instance is occupied".into());
                }
                if let Some(old) = fact.installs.get(&notice.profile)
                    && serde_json::to_value(old)? != serde_json::to_value(&notice)?
                {
                    return Err("install barrier target changed".into());
                }
                fact.installs.insert(notice.profile.clone(), notice.clone());
            }
            Barrier::Readiness(notice) | Barrier::Admit(notice) => {
                let m::Request::GameResources {
                    profile,
                    target,
                    instance_index,
                } = &fact.request
                else {
                    return Err("operation cannot download game resources".into());
                };
                let spec_mumu = notice.spec.transport.mumu_session();
                if notice.profile != *profile
                    || notice.target != *target
                    || spec_mumu.map(|(_, idx)| idx) != Some(*instance_index)
                {
                    return Err("readiness differs from the scheduled APK target".into());
                }
                let ordinal = notice.ordinal as usize;
                if notice.operation_id != id
                    || fact.admission.profiles.get(ordinal) != Some(&notice.profile)
                    || !target_valid(&notice.target)
                    || notice.spec.attempt_id != format!("{id}-ready-{ordinal}")
                    || notice.worker_root
                        != fact.root.join(format!("resource-ready-{ordinal}/worker"))
                    || notice.spec.work_dir
                        != fact.root.join(format!("resource-ready-{ordinal}/work"))
                    || notice.spec.callbacks != notice.spec.work_dir.join("callbacks.jsonl")
                    || fact.mumu_root.as_deref() != spec_mumu.map(|(root, _)| root)
                {
                    return Err("readiness request differs from admitted private attempt".into());
                }
                notice.spec.validate()?;
                if self.observed_collision(id, &notice.spec) {
                    return Err("readiness instance is already occupied".into());
                }
                if admitting
                    && (!fact.readiness.contains_key(&notice.ordinal)
                        || !notice.worker_root.is_dir())
                {
                    return Err("readiness process was not durably prepared".into());
                }
                if let Some(old) = fact.readiness.get(&notice.ordinal)
                    && serde_json::to_value(old)? != serde_json::to_value(&notice)?
                {
                    return Err("readiness request is immutable".into());
                }
                for dependency in &notice.dependencies {
                    if !fact.snapshot_roots.contains(&dependency.root)
                        || dependency.id.len() != 64
                        || !dependency
                            .id
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
                    {
                        return Err("readiness dependency is outside frozen roots".into());
                    }
                    if !fact
                        .dependencies
                        .iter()
                        .any(|old| old.root == dependency.root && old.id == dependency.id)
                    {
                        fact.dependencies.push(dependency.clone());
                    }
                }
                if notice.worker_root.exists() {
                    let identity = planner_runtime::worker::read_identity(
                        &notice.worker_root,
                        &notice.spec.attempt_id,
                    )?;
                    if !crate::security::process_alive(identity.pid, &identity.created_at)? {
                        return Err("readiness process identity changed".into());
                    }
                    fact.identities.insert(notice.ordinal, identity);
                }
                fact.readiness.insert(notice.ordinal, notice);
            }
        }
        changes.push(change(
            &self.store,
            "maintenance.operation",
            id,
            Some(json!(&fact)),
        )?);
        self.store.commit_control(
            &changes,
            &[OperationChange {
                operation,
                expected: Some(expected),
                at: self.runtime.now(),
            }],
            &[],
        )?;
        self.jobs
            .get_mut(id)
            .unwrap()
            .kind
            .maintenance_mut()
            .unwrap()
            .fact = fact;
        Ok(())
    }
    pub(super) fn maintenance_done(
        &mut self,
        id: &str,
        result: std::result::Result<m::Outcome, String>,
    ) {
        let Some(mut job) = self.jobs.remove(id) else {
            return;
        };
        job.preparing = false;
        let Some(state) = job.kind.maintenance_mut() else {
            self.jobs.insert(id.into(), job);
            return;
        };
        let mut fact = state.fact.clone();
        let completed_apk_batch = matches!(fact.request, m::Request::GameUpdate);
        let mut changes = Vec::new();
        let mut unknown = false;
        let mut success = false;
        let mut response = None;
        let mut activity_lifetimes = vec![];
        if let Ok(outcome) = result {
            success = outcome.succeeded();
            let shape_valid = match (&fact.request, &outcome.response) {
                (
                    m::Request::GameInspect { .. } | m::Request::GameUpdate,
                    m::Response::Game(report),
                ) => report
                    .units
                    .iter()
                    .map(|unit| &unit.apk.profile)
                    .eq(fact.admission.profiles.iter()),
                (m::Request::GameResources { profile, .. }, m::Response::GameResources(report)) => {
                    &report.profile == profile
                }
                (m::Request::NewsCollect { .. }, m::Response::News(_))
                | (
                    m::Request::ResourcePrepareAndCheck | m::Request::ResourceUpdate,
                    m::Response::Resource(_),
                )
                | (m::Request::CacheClean, m::Response::Cache(_)) => true,
                (m::Request::AssetsPrepare { .. }, m::Response::Assets(report)) => {
                    report.status == "exported"
                        && outcome
                            .asset_pins
                            .iter()
                            .any(|pin| pin.prepared.identity == report.identity)
                }
                (m::Request::ActivityFetch, m::Response::Activity(report)) => {
                    report.catalog_commit.len() == 40 && !outcome.pins.is_empty()
                }
                (
                    m::Request::RuntimeEnsure | m::Request::RuntimePrepare,
                    m::Response::Runtime(report),
                ) => !report.core_version.is_empty() && !outcome.pins.is_empty(),
                _ => false,
            };
            unknown |= !shape_valid;
            unknown |= fact.identities.values().any(|identity| {
                !matches!(
                    crate::security::process_alive(identity.pid, &identity.created_at),
                    Ok(false)
                )
            });
            for pin in &outcome.pins {
                if let Some(root) = pin.snapshot.directory.parent().and_then(Path::parent) {
                    let dependency = m::Dependency {
                        root: root.to_owned(),
                        id: pin.snapshot.id.clone(),
                    };
                    if !fact
                        .dependencies
                        .iter()
                        .any(|old| old.root == dependency.root && old.id == dependency.id)
                    {
                        fact.dependencies.push(dependency);
                    }
                } else {
                    unknown = true;
                }
            }
            for pin in &outcome.asset_pins {
                let dependency = crate::runtime::AssetDependency {
                    cache: fact.cache.clone(),
                    id: pin.prepared.identity.clone(),
                    budget: pin.manifest.assets.iter().map(|asset| asset.size).sum(),
                };
                fact.asset_dependencies.push(dependency);
            }
            if !unknown && let m::Response::Activity(report) = &outcome.response {
                activity_lifetimes = report.lifetimes.clone();
            }
            match (&fact.request, &outcome.response) {
                (m::Request::GameUpdate, m::Response::Game(report)) if shape_valid => {
                    let installed = report
                        .units
                        .iter()
                        .any(|unit| unit.apk.status == UnitStatus::UpdatedResourcesPending);
                    let completion = (|| -> Result<_> {
                        let mut pending = Vec::new();
                        let mut unresolved = Vec::new();
                        for unit in &report.units {
                            let apk = &unit.apk;
                            let install = fact.installs.get(&apk.profile);
                            if apk.status == UnitStatus::RecoveryRequired {
                                unresolved.push(apk.profile.clone());
                            }
                            if apk.status == UnitStatus::UpdatedResourcesPending
                                && !install.is_some_and(|notice| {
                                    Some(notice.instance_index) == apk.index
                                        && Some(&notice.target) == apk.current.as_ref()
                                })
                            {
                                return Err("APK result differs from install admission".into());
                            }
                            if installed
                                && matches!(
                                    apk.status,
                                    UnitStatus::UpdatedResourcesPending | UnitStatus::UpToDate
                                )
                                && apk.current.as_ref() == Some(&report.latest.metadata)
                                && let Some(index) = apk.index
                            {
                                pending.push(change(&self.store, "game.resource.pending", &apk.profile, Some(json!({
                                    "target":report.latest.metadata, "operation_id":id,
                                    "instance_index":index, "mumu_root":fact.mumu_root, "pending_at":self.runtime.now(),
                                })))?);
                            }
                        }
                        Ok((pending, unresolved))
                    })();
                    if let Ok((pending, unresolved)) = completion {
                        unknown |= report.recovery_required || !unresolved.is_empty();
                        fact.unresolved_installs = Some(unresolved);
                        changes.extend(pending);
                    } else {
                        unknown = true;
                    }
                }
                (
                    m::Request::GameResources {
                        profile, target, ..
                    },
                    m::Response::GameResources(result),
                ) if shape_valid => {
                    unknown |= result.recovery_required;
                    if let m::ResourceStatus::Ready {
                        target: verified,
                        evidence,
                        report,
                    } = &result.resources
                    {
                        let completed = (|| -> Result<_> {
                            let notice =
                                fact.readiness.get(&0).ok_or("readiness was not admitted")?;
                            if unknown
                                || verified != target
                                || !fact.identities.contains_key(&0)
                                || notice.target != *target
                                || notice.spec.attempt_id != report.attempt_id
                                || notice.spec.callbacks != report.callbacks
                                || !report.enhanced_screenshot
                                || !matches!(report.outcome, TransportOutcome::ChainsCompleted)
                                || evidence.is_empty()
                                || evidence.iter().any(|reference| {
                                    reference.callback_log != report.callbacks
                                        || reference.line == 0
                                })
                            {
                                return Err(
                                    "resource readiness evidence differs from the admitted task"
                                        .into(),
                                );
                            }
                            let pending = self
                                .store
                                .fact("game.resource.pending", profile)?
                                .ok_or("resource task no longer pending")?;
                            if serde_json::from_value::<ApkInfo>(pending.value["target"].clone())?
                                != *target
                            {
                                return Err("resource task target changed".into());
                            }
                            Ok([
                                FactChange {
                                    namespace: "game.resource.pending".into(),
                                    key: profile.clone(),
                                    expected: Some(pending.version),
                                    value: None,
                                },
                                change(
                                    &self.store,
                                    "game.resource.ready",
                                    profile,
                                    Some(json!({
                                        "target":target,"operation_id":id,"evidence":evidence,"report":report,"observed_at":self.runtime.now()
                                    })),
                                )?,
                            ])
                        })();
                        if let Ok(completed) = completed {
                            changes.extend(completed);
                        } else {
                            unknown = true;
                        }
                    }
                }
                _ => {}
            }
            match serde_json::to_value(&outcome.response) {
                Ok(value) => response = Some(value),
                Err(_) => unknown = true,
            }
            state._pins = outcome.pins;
            state._asset_pins = outcome.asset_pins;
        } else {
            unknown = !fact.installs.is_empty() || !fact.readiness.is_empty();
        }
        state.fact = fact.clone();
        let completion = (|| -> Result<()> {
            changes.extend(crate::activity_state::remember(
                &self.store,
                &activity_lifetimes,
                &[],
            )?);
            let mut operation = self.store.get(id)?.ok_or("maintenance operation missing")?;
            let expected = operation.status;
            operation.status = if unknown {
                Status::RecoveryRequired
            } else if job.cancel.is_cancelled() {
                Status::Cancelled
            } else if success {
                Status::Succeeded
            } else {
                Status::Failed
            };
            let mut result = response.unwrap_or_else(|| json!({}));
            result["binding"] = json!(&fact);
            operation.result = Some(result);
            operation.error = if success && !unknown {
                None
            } else {
                Some(
                    if unknown {
                        "maintenance outcome is unknown; emulator and dependencies remain isolated"
                    } else {
                        "maintenance did not complete every requested unit"
                    }
                    .into(),
                )
            };
            changes.push(change(
                &self.store,
                "maintenance.operation",
                id,
                Some(json!(&fact)),
            )?);
            self.store.commit_control(
                &changes,
                &[OperationChange {
                    operation,
                    expected: Some(expected),
                    at: self.runtime.now(),
                }],
                &[],
            )?;
            Ok(())
        })();
        let persisted = completion.is_ok();
        if unknown || !persisted {
            if completion.is_err() {
                state.fact.unresolved_installs = None;
            }
            job.require_recovery();
            self.jobs.insert(id.into(), job);
            if completion.is_err() {
                let _ = self.store.quarantine(
                    id,
                    "maintenance result persistence failed; ownership retained",
                );
            }
        } else {
            let preserve = !success && !job.cancel.is_cancelled();
            self.finalize_job_work(
                id,
                Some("maintenance"),
                if preserve { "failed" } else { "succeeded" },
                preserve,
                preserve.then(|| {
                    json!({
                        "operation_id": id,
                        "request": fact.request,
                    })
                }),
            );
            if matches!(fact.request, m::Request::CacheClean)
                && success
                && let Some(snapshot) = self.snapshot.as_ref()
            {
                let policy =
                    planner_core::state::CleanupPolicy::from_config(&snapshot.config.cleanup);
                let _ = self.store.cleanup(self.runtime.now(), policy);
            }
        }
        self.update_maintenance_gate();
        if completed_apk_batch && persisted {
            let _ = self.schedule_game_resources(self.runtime.now());
        }
    }
    pub(super) fn release_completed_jobs(&mut self) {
        self.jobs.retain(|id, job| {
            job.preparing || job.worker.is_some() || !self.store.is_archived(id).unwrap_or(false)
        });
        self.update_maintenance_gate();
    }
}
