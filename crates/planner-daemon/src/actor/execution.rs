//! Accept and prepare temporary execution requests.
use super::job::{Job, JobKind, TemporaryExecution, finish_static};
use super::{Actor, Message, wake_actor};
use crate::protocol::{ApiError, Code, Reply};
use crate::random_id;
use crate::runtime::{Binding, Execution, Prepared};
use planner_core::state::{Request as StoredRequest, Status};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::time::Instant;

pub(super) fn same_mumu_root(root: &Path, other: &Path) -> bool {
    if root == other {
        return true;
    }
    match (root.canonicalize(), other.canonicalize()) {
        (Ok(root), Ok(other)) => root == other,
        _ => true,
    }
}

impl Actor {
    pub(super) fn cancel_job(&mut self, target: Option<&str>) {
        if let Some(job) = target.and_then(|id| self.jobs.get_mut(id)) {
            job.request_stop();
        }
    }
    pub(super) fn execute(&mut self, execution: Execution) -> Reply {
        execution.validate().map_err(|_| {
            ApiError::new(Code::InvalidRequest, "invalid static tasks or attachments")
        })?;
        if let Some(old) = self.store.find(&execution.idempotency_key)? {
            if old.request.action != "execution.run" || old.request.params != json!(&execution) {
                return Err(ApiError::new(
                    Code::Conflict,
                    "idempotency key has different parameters",
                ));
            }
            return Ok(json!({"operation_id":old.id,"accepted":true}));
        }
        if self
            .jobs
            .values()
            .filter(|job| !job.is_recovering())
            .count()
            >= 4
        {
            return Err(ApiError::new(Code::Busy, "execution concurrency limit"));
        }
        if self.draining {
            return Err(ApiError::new(Code::Unavailable, "daemon is draining"));
        }
        if self.maintenance_pending {
            return Err(ApiError::new(
                Code::Busy,
                "automatic game maintenance is pending",
            ));
        }
        if execution
            .latest_start_at
            .is_some_and(|end| self.runtime.now() > end)
        {
            return Err(ApiError::new(
                Code::DeadlineExceeded,
                "latest start deadline expired",
            ));
        }
        let snapshot = self.config()?.clone();
        let profile = snapshot
            .config
            .profiles
            .iter()
            .find(|p| p.name == execution.profile && p.enabled)
            .ok_or_else(|| ApiError::new(Code::InvalidRequest, "profile is missing or disabled"))?;
        let emulator_name = execution
            .emulator
            .as_deref()
            .unwrap_or_else(|| profile.emulator_name());
        let emulator = planner_runtime::mumu::name_key(emulator_name);
        if !execution.yield_to_schedule && snapshot.config.shared_emulator(&emulator) {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "use daily.run or queue.run to start the configured account on a shared emulator",
            ));
        }
        if self.maintenance_conflict(
            std::slice::from_ref(&execution.profile),
            std::slice::from_ref(&emulator),
            false,
        ) {
            return Err(ApiError::new(
                Code::Conflict,
                "emulator is occupied or requires recovery",
            ));
        }
        if self.resource_pending_on(&execution.profile, execution.emulator.as_deref())? {
            return Err(ApiError::new(
                Code::Unavailable,
                "game resources require verified maintenance readiness",
            ));
        }
        let id = random_id();
        let root = crate::retention::work_root(&self.options.state_dir, &id);
        fs::create_dir_all(&root).map_err(|_| {
            ApiError::new(Code::InternalError, "private request directory unavailable")
        })?;
        let attachments = root.join("attachments");
        fs::create_dir(&attachments)
            .map_err(|_| ApiError::new(Code::InternalError, "attachment directory unavailable"))?;
        for (name, content) in &execution.attachments {
            let path = attachments.join(
                planner_runtime::snapshots::safe_path(name)
                    .map_err(|_| ApiError::new(Code::InvalidRequest, "invalid attachment name"))?,
            );
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|_| ApiError::new(Code::InternalError, "attachment write failed"))?;
            }
            fs::write(path, content)
                .map_err(|_| ApiError::new(Code::InternalError, "attachment write failed"))?;
        }
        let binding = Binding {
            activity_lifetimes: vec![],
            asset_dependencies: Vec::new(),
            executor_request: None,
            business_manifest: Vec::new(),
            activity_scope: Vec::new(),
            diagnostics: Vec::new(),
            profile: profile.name.clone(),
            emulator_name: emulator_name.into(),
            dependencies: Vec::new(),
            spec: None,
        };
        let operation = self.store.reserve_execution(
            &id,
            StoredRequest {
                action: "execution.run".into(),
                profile: Some(execution.profile.clone()),
                idempotency_key: execution.idempotency_key.clone(),
                config_revision: snapshot.revision.clone(),
                params: json!(&execution),
                latest_start_at: execution.latest_start_at,
            },
            self.runtime.now(),
            json!(binding),
        )?;
        let kind = if execution.yield_to_schedule {
            JobKind::Temporary(TemporaryExecution::default())
        } else {
            JobKind::Static
        };
        let job = Job::preparing(root.clone(), kind);
        let cancel = job.cancel.clone();
        self.jobs.insert(id.clone(), job);
        let runtime = self.runtime.clone();
        let sender = self.sender.clone();
        let prepare_id = id.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let log_sender = sender.clone();
                runtime.prepare_logged(
                    &prepare_id,
                    &execution,
                    &snapshot,
                    &root,
                    &cancel,
                    &move |record| {
                        let _ = log_sender.send(Message::Log(record));
                    },
                )
            }))
            .unwrap_or_else(|_| Err("preparation worker panicked".into()))
            .map_err(|_| "preparation failed; no game action admitted".into());
            let _ = sender.send(Message::Prepared(prepare_id, Box::new(result)));
        });
        Ok(json!({"operation_id":operation.id,"accepted":true}))
    }
    pub(super) fn prepared(&mut self, id: &str, result: std::result::Result<Prepared, String>) {
        // Names can change outside the daemon. The observed index is the final occupancy identity.
        let collision = result
            .as_ref()
            .ok()
            .and_then(|p| p.binding.spec.as_ref())
            .is_some_and(|spec| self.observed_collision(id, spec));
        let result = if collision {
            Err("observed emulator index is occupied".into())
        } else {
            result
        };
        let Some(job) = self.jobs.get_mut(id) else {
            return;
        };
        job.preparing = false;
        let now = self.runtime.now();
        if job.cancel.is_cancelled() {
            if finish_static(&mut self.store, id, job, Status::Cancelled, None, None, now).is_ok() {
                self.jobs.remove(id);
                self.finalize_job_work(id, None, "cancelled", false, None);
            }
            return;
        }
        match result {
            Err(_) => {
                if finish_static(
                    &mut self.store,
                    id,
                    job,
                    Status::Failed,
                    None,
                    Some("preparation did not complete; no game action admitted"),
                    now,
                )
                .is_ok()
                {
                    self.jobs.remove(id);
                    self.finalize_job_work(
                        id,
                        None,
                        "failed",
                        true,
                        Some(json!({"operation_id": id, "reason": "preparation failed"})),
                    );
                }
            }
            Ok(prepared) => {
                let version = self
                    .store
                    .fact("execution", id)
                    .ok()
                    .flatten()
                    .map(|f| f.version);
                if self
                    .store
                    .put_fact("execution", id, version, json!(&prepared.binding))
                    .is_err()
                {
                    job.prepared = Some(prepared);
                    job.require_recovery();
                    let _ = self
                        .store
                        .quarantine(id, "prepared dependency persistence failed");
                    return;
                }
                job.prepared = Some(prepared);
                match self
                    .runtime
                    .start(job.prepared.as_ref().unwrap(), &job.root)
                {
                    Ok(mut worker) => {
                        worker.set_wake(wake_actor(&self.sender));
                        job.worker = Some(worker);
                        job.started = Instant::now();
                    }
                    Err(_) => {
                        if finish_static(
                            &mut self.store,
                            id,
                            job,
                            Status::Failed,
                            None,
                            Some("worker could not start before admission"),
                            now,
                        )
                        .is_ok()
                        {
                            self.jobs.remove(id);
                            self.finalize_job_work(
                                id,
                                None,
                                "failed",
                                true,
                                Some(
                                    json!({"operation_id": id, "reason": "worker could not start"}),
                                ),
                            );
                        }
                    }
                }
            }
        }
    }
}
