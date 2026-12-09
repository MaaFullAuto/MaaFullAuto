//! Restore interrupted jobs and confirm their previous workers exited.
use super::job::{Job, JobKind, TemporaryExecution, finish_static};
use super::{Actor, Message};
use crate::daily::Phase;
use crate::runtime::{Binding, Prepared};
use crate::{Result, daily};
use planner_core::state::Status;
use planner_runtime::snapshots::SnapshotStore;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};

impl Actor {
    pub(super) fn reap_interrupted_jobs(&mut self) {
        let pending: Vec<_> = self
            .jobs
            .iter()
            .filter(|(_, job)| job.recovery_wait(Instant::now()) == Some(Duration::ZERO))
            .map(|(id, job)| {
                (
                    id.clone(),
                    job.kind.occurrence().map(str::to_owned),
                    job.root.clone(),
                )
            })
            .collect();
        for (id, occurrence, root) in pending {
            let identity = (|| -> Result<Option<planner_runtime::worker::ProcessIdentity>> {
                if let Some(occurrence) = &occurrence {
                    let row =
                        daily::get(&self.store, occurrence)?.ok_or("daily occurrence missing")?;
                    if !matches!(
                        row.phase,
                        Phase::Preparing | Phase::Running | Phase::RecoveryRequired
                    ) || row.attempt_id.as_deref() != Some(&id)
                    {
                        return Err("recovery no longer owns this attempt".into());
                    }
                }
                let identity = match self.store.fact("worker", &id)? {
                    Some(fact) => Some(serde_json::from_value::<
                        planner_runtime::worker::ProcessIdentity,
                    >(fact.value)?),
                    None => match std::fs::metadata(root.join("worker/process-identity.json")) {
                        // A worker without published identity could never be admitted.
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                        _ => Some(planner_runtime::worker::read_identity(
                            &root.join("worker"),
                            &id,
                        )?),
                    },
                };
                if identity
                    .as_ref()
                    .is_some_and(|identity| identity.attempt_id != id)
                {
                    return Err("worker identity differs".into());
                }
                Ok(identity)
            })();
            match identity {
                Ok(Some(identity)) => {
                    self.jobs.get_mut(&id).unwrap().preparing = true;
                    let sender = self.sender.clone();
                    std::thread::spawn(move || {
                        let exited =
                            crate::security::stop_process(identity.pid, &identity.created_at)
                                .unwrap_or(false);
                        let _ = sender.send(Message::RecoveryDone(id, exited));
                    });
                }
                Ok(None) => self.recovery_done(&id, true),
                Err(_) => self.recovery_done(&id, false),
            }
        }
    }

    pub(super) fn recovery_done(&mut self, id: &str, exited: bool) {
        let Some(job) = self.jobs.get_mut(id) else {
            return;
        };
        job.preparing = false;
        let resolved = exited
            && if let Some(occurrence) = job.kind.occurrence() {
                daily::recovered_after_exit(&mut self.store, occurrence, id, self.runtime.now())
                    .is_ok()
            } else if let Some(task) = job.kind.temporary() {
                let cancelled = task.yielded_to.is_some()
                    || self
                        .store
                        .get(id)
                        .ok()
                        .flatten()
                        .is_some_and(|operation| operation.cancel_requested);
                let (status, reason) = if cancelled {
                    (Status::Cancelled, None)
                } else {
                    (
                        Status::Failed,
                        Some("daemon stopped before result; worker exit confirmed"),
                    )
                };
                finish_static(
                    &mut self.store,
                    id,
                    job,
                    status,
                    Some(json!({"business_verified":false})),
                    reason,
                    self.runtime.now(),
                )
                .is_ok()
            } else {
                false
            };
        if resolved {
            self.jobs.remove(id);
            self.finalize_job_work(
                id,
                None,
                "recovered",
                true,
                Some(json!({"operation_id": id, "reason": "recovered after daemon restart"})),
            );
        } else {
            job.defer_recovery();
        }
    }

    pub(super) fn restore(&mut self) -> Result<()> {
        for operation in self.store.current()? {
            if operation.status == Status::Queued
                || operation.status.terminal()
                || !matches!(
                    operation.request.action.as_str(),
                    "execution.run" | "daily.attempt"
                )
            {
                continue;
            }
            let execution = self.store.fact("execution", &operation.id)?;
            let temporary = (operation.request.action == "execution.run"
                && operation.request.params["yield_to_schedule"] == true)
                .then(|| TemporaryExecution {
                    yielded_to: execution.as_ref().and_then(|fact| {
                        fact.value["yielded_to_schedule"]
                            .as_str()
                            .map(str::to_owned)
                    }),
                });
            let binding =
                execution.and_then(|fact| serde_json::from_value::<Binding>(fact.value).ok());
            let mut pins = Vec::new();
            let mut asset_pins = Vec::new();
            if let Some(binding) = &binding {
                for dependency in &binding.asset_dependencies {
                    if let Ok(pin) = planner_assets::prepare::pin(
                        &dependency.cache,
                        &dependency.id,
                        dependency.budget,
                    ) {
                        asset_pins.push(Arc::new(pin));
                    }
                }
                for dependency in &binding.dependencies {
                    if let Ok(pin) = SnapshotStore::new(&dependency.root)
                        .and_then(|store| store.pin(&dependency.id))
                    {
                        pins.push(Arc::new(pin));
                    }
                }
            }
            let prepared = binding.map(|binding| Prepared {
                binding,
                pins,
                asset_pins,
                initial_report: None,
            });
            let kind =
                if let Some(occurrence_id) = operation.request.params["occurrence_id"].as_str() {
                    JobKind::Daily {
                        occurrence_id: occurrence_id.to_owned(),
                    }
                } else if let Some(temporary) = temporary {
                    JobKind::Temporary(temporary)
                } else {
                    JobKind::Static
                };
            let work_dir = crate::retention::work_root(&self.options.state_dir, &operation.id);
            let legacy_dir = self
                .options
                .state_dir
                .join(crate::retention::LEGACY_OPERATIONS_DIR)
                .join(&operation.id);
            let root = if !work_dir.exists() && legacy_dir.exists() {
                legacy_dir
            } else {
                work_dir
            };
            self.jobs
                .insert(operation.id, Job::recovering(root, kind, prepared));
        }
        Ok(())
    }
}
