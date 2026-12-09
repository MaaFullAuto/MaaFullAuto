//! Prepare account observations and persist their terminal results.
use super::job::{Job, JobKind};
use super::{Actor, Message};
use crate::protocol::{self, ApiError, Code, Reply};
use crate::{daily, random_id};
use planner_core::state::{Request as StoredRequest, Status};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;

impl Actor {
    pub(super) fn account(&mut self, params: Value) -> Reply {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct P {
            profile: String,
            idempotency_key: String,
        }
        let p: P = protocol::parse(params.clone())?;
        if let Some(ack) = daily::ack_if_known(&self.store, "account.context.fetch", &params)? {
            return Ok(ack);
        }
        if !self.runtime.account_available() {
            return Err(ApiError::new(
                Code::Unavailable,
                "account observation unavailable",
            ));
        }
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
            return Err(ApiError::new(Code::Busy, "preparation concurrency limit"));
        }
        let snapshot = self.config()?.clone();
        if !snapshot
            .config
            .profiles
            .iter()
            .any(|profile| profile.name == p.profile && profile.enabled)
        {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "profile is missing or disabled",
            ));
        }
        let now = self.runtime.now();
        let id = random_id();
        let root = crate::retention::work_root(&self.options.state_dir, &id);
        fs::create_dir_all(&root).map_err(|_| {
            ApiError::new(Code::InternalError, "private request directory unavailable")
        })?;
        let operation = planner_core::state::Operation {
            id: id.clone(),
            request: StoredRequest {
                action: "account.context.fetch".into(),
                profile: Some(p.profile.clone()),
                idempotency_key: p.idempotency_key,
                config_revision: snapshot.revision.clone(),
                params,
                latest_start_at: None,
            },
            status: Status::Running,
            cancel_requested: false,
            result: None,
            error: None,
        };
        self.store.commit_control(
            &[],
            &[planner_core::state::OperationChange {
                operation,
                expected: None,
                at: now,
            }],
            &[],
        )?;
        let job = Job::preparing(root, JobKind::AccountObservation);
        let cancel = job.cancel.clone();
        self.jobs.insert(id.clone(), job);
        let sender = self.sender.clone();
        let runtime = self.runtime.clone();
        let prepare_id = id.clone();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runtime.account(&snapshot, &p.profile, now, &cancel)
            }))
            .unwrap_or_else(|_| Err("account preparation panicked".into()))
            .map_err(|_| "account observation failed".to_owned());
            let _ = sender.send(Message::AccountObserved(prepare_id, result));
        });
        Ok(json!({"operation_id":id,"accepted":true}))
    }
    pub(super) fn account_observed(
        &mut self,
        id: &str,
        result: std::result::Result<Value, String>,
    ) {
        let Some(job) = self.jobs.get_mut(id) else {
            return;
        };
        if !matches!(job.kind, JobKind::AccountObservation) {
            return;
        }
        job.preparing = false;
        let (status, result, error) = if job.cancel.is_cancelled() {
            (Status::Cancelled, None, None)
        } else {
            match result {
                Ok(value) => (Status::Succeeded, Some(value), None),
                Err(_) => (
                    Status::Failed,
                    None,
                    Some("account observation failed; no inventory fallback was used".into()),
                ),
            }
        };
        if self
            .store
            .finish_at(id, status, result, error, self.runtime.now())
            .is_ok()
        {
            self.jobs.remove(id);
            self.finalize_job_work(id, None, "account", false, None);
        } else {
            job.require_recovery();
            let _ = self
                .store
                .quarantine(id, "account completion persistence failed");
        }
    }
}
