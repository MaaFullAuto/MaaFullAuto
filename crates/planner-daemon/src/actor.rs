//! Single-writer control actor. Only preparation threads perform blocking network work.
mod account;
mod automatic_maintenance;
mod background;
mod configuration;
mod daily_dispatch;
mod execution;
mod job;
mod lifecycle;
mod mailbox;
mod maintenance_control;
mod publication;
mod recovery;
mod rpc;
#[cfg(test)]
mod tests;
mod worker_events;

pub use lifecycle::{Running, start, start_with_maintenance};
use mailbox::wake_actor;
pub use mailbox::{Handle, Message, Subscription};

use crate::runtime::{Prepared, Runtime};
use crate::{Endpoint, Options};
use job::Job;
use planner_core::config::Snapshot;
use planner_core::state::{Event, Store};
use planner_runtime::cancellation::Cancellation;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::SyncSender;

struct Actor {
    emulator_startup: Option<Arc<Cancellation>>,
    boss_key: crate::boss_key::Toggle,
    options: Options,
    endpoint: Endpoint,
    store: Store,
    snapshot: Option<Snapshot>,
    observed_revision: Option<String>,
    runtime: Arc<dyn Runtime>,
    sender: SyncSender<Message>,
    integrations: crate::integrations::Clients,
    jobs: BTreeMap<String, Job>,
    waiting_for_handoff: BTreeMap<String, (Prepared, i64)>,
    audits: BTreeMap<String, Arc<Cancellation>>,
    checkin_inflight: BTreeSet<String>,
    arkgacha_inflight: BTreeSet<String>,
    subscribers: BTreeMap<String, (SyncSender<Event>, Arc<AtomicBool>)>,
    log_subscribers: BTreeMap<String, SyncSender<()>>,
    last_log: u64,
    last_event: u64,
    active_alerts: BTreeMap<String, Value>,
    draining: bool,
    store_failed: bool,
    restart: bool,
    force: bool,
    queries: usize,
    maintenance: bool,
    maintenance_pending: bool,
    automatic_started_at: i64,
    activity_gc_at: Option<i64>,
    maintenance_backend: Option<Arc<dyn crate::maintenance::Backend>>,
}

impl Actor {
    pub(super) fn finalize_job_work(
        &mut self,
        id: &str,
        profile: Option<&str>,
        status: &str,
        preserve_diagnostics: bool,
        summary: Option<Value>,
    ) {
        let resolved_profile = profile.map(str::to_owned).or_else(|| {
            self.store
                .get(id)
                .ok()
                .flatten()
                .and_then(|op| op.request.profile)
        });
        let diagnostics_days = self
            .snapshot
            .as_ref()
            .map_or(7, |s| s.config.cleanup.diagnostics_days);
        let outcome = crate::retention::finalize_work_dir(
            &self.options.state_dir,
            id,
            resolved_profile.as_deref(),
            status,
            preserve_diagnostics,
            diagnostics_days,
            self.runtime.now(),
            summary,
        );
        if let Some(profile) = resolved_profile.as_deref() {
            crate::retention::update_history_callback_logs(
                &mut self.store,
                profile,
                id,
                &outcome.callback_logs,
            );
        }
    }
}
