//! Automatic maintenance uses exactly the explicit maintenance admission path.
use super::Actor;
use crate::{Result, daily};
use planner_core::state::{Status, Store};
use serde_json::{Value, json};

use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Clock {
    revision: Option<String>,
    next_at: i64,
    pending_at: Option<i64>,
    operation_id: Option<String>,
    last_operation_id: Option<String>,
    last_status: Option<Status>,
    #[serde(default)]
    admission_error: Option<Value>,
}
impl Clock {
    fn new(revision: Option<String>, next_at: i64) -> Self {
        Self {
            revision,
            next_at,
            pending_at: None,
            operation_id: None,
            last_operation_id: None,
            last_status: None,
            admission_error: None,
        }
    }
}
fn day(now: i64) -> planner_core::Result<String> {
    Ok(chrono::DateTime::from_timestamp(now, 0)
        .ok_or_else(|| planner_core::Error::Invalid("invalid maintenance clock".into()))?
        .with_timezone(&chrono_tz::Asia::Shanghai)
        .date_naive()
        .to_string())
}
pub(super) fn migrate_exemption(store: &mut Store, now: i64) -> Result<()> {
    use super::maintenance_control::change;
    let namespace = daily::MAINTENANCE_EXEMPTION;
    if store.fact(namespace, "latest")?.is_some() {
        return Ok(());
    }
    let today = day(now)?;
    let receipt = daily::prior_maintenance_exemption(store, now, &today)?;
    let mut changes = Vec::new();
    let legacy = store.fact("maintenance.login", "current")?;
    if receipt.is_none()
        && legacy
            .as_ref()
            .is_some_and(|fact| fact.value["day"] == today)
        && let Some(timer) = store.fact("maintenance.clock", "game")?
    {
        let mut clock: Clock = serde_json::from_value(timer.value)?;
        // The login rule may already have advanced today's unsubmitted update to tomorrow.
        if let Some(due) = clock.next_at.checked_sub(86400)
            && day(due)? == today
            && clock.pending_at.is_none()
            && store.find(&format!("automatic-game:{due}"))?.is_none()
        {
            clock.next_at = due;
            changes.push(change(
                store,
                "maintenance.clock",
                "game",
                Some(json!(clock)),
            )?);
        }
    }
    // A stored null also marks the archive backfill as complete.
    changes.push(change(
        store,
        namespace,
        "latest",
        Some(receipt.unwrap_or(Value::Null)),
    )?);
    if legacy.is_some() {
        changes.push(change(store, "maintenance.login", "current", None)?);
    }
    store.commit_control(&changes, &[], &[])?;
    Ok(())
}
impl Actor {
    pub(super) fn todays_exemption(&self, now: i64) -> planner_core::Result<Option<Value>> {
        let today = day(now)?;
        Ok(self
            .store
            .fact(daily::MAINTENANCE_EXEMPTION, "latest")?
            .map(|fact| fact.value)
            .filter(|value| {
                value["day"] == today && value["finished_at"].as_i64().is_some_and(|at| at <= now)
            }))
    }
    fn timer(&self, key: &str) -> Result<Option<Clock>> {
        self.store
            .fact("maintenance.clock", key)?
            .map(|fact| serde_json::from_value(fact.value).map_err(Into::into))
            .transpose()
    }
    fn save_timer(&mut self, key: &str, clock: &Clock) -> Result<()> {
        let value = serde_json::to_value(clock)?;
        let old = self.store.fact("maintenance.clock", key)?;
        if old.as_ref().is_none_or(|old| old.value != value) {
            self.store
                .put_fact("maintenance.clock", key, old.map(|old| old.version), value)?;
        }
        Ok(())
    }
    fn finish_timer(&self, clock: &mut Clock, apk_batch: bool) -> Result<()> {
        if let Some(id) = &clock.operation_id
            && let Some(operation) = self.store.get(id)?
            && (operation.status.terminal()
                || apk_batch && operation.status == Status::RecoveryRequired)
        {
            clock.last_status = Some(operation.status);
            clock.last_operation_id = Some(id.clone());
            clock.operation_id = None;
        }
        Ok(())
    }
    pub(super) fn wall_deadline(&self, now: i64) -> Result<Option<i64>> {
        let Some(config) = &self.snapshot else {
            return Ok(None);
        };
        if self.draining || self.maintenance_backend.is_none() {
            return Ok(None);
        }
        let mut deadlines = Vec::new();
        if config.config.game_update.enabled
            && config.config.profiles.iter().any(|profile| profile.enabled)
        {
            let at = match self.timer("game")? {
                Some(clock) => clock.next_at,
                None => crate::maintenance::next_update_at(&config.config.game_update, now, false)?,
            };
            deadlines.push(at);
        }
        if config.config.cleanup.enabled {
            let at = self
                .timer("cache")?
                .map_or(self.automatic_started_at.saturating_add(60), |clock| {
                    clock.next_at
                });
            deadlines.push(at);
        }
        deadlines.extend(
            self.store
                .facts("game.resource.pending")?
                .into_iter()
                .filter_map(|(_, fact)| fact.value["retry_at"].as_i64()),
        );
        Ok(deadlines.into_iter().filter(|at| *at > now).min())
    }

    pub(super) fn automatic_maintenance(&mut self, now: i64) -> Result<()> {
        self.maintenance_pending = false;
        if self.draining || self.snapshot.is_none() || self.maintenance_backend.is_none() {
            return Ok(());
        }
        let Some(config) = self.snapshot.clone() else {
            return Ok(());
        };
        if config.config.game_update.enabled
            && config.config.profiles.iter().any(|profile| profile.enabled)
        {
            let mut clock = self.timer("game")?.unwrap_or(Clock::new(
                Some(config.revision.clone()),
                crate::maintenance::next_update_at(&config.config.game_update, now, true)?,
            ));
            self.finish_timer(&mut clock, true)?;
            if clock.revision.as_deref() != Some(&config.revision) {
                clock.revision = Some(config.revision.clone());
                // The workspace revision also includes profiles. Rebase only if the time changed.
                if crate::maintenance::next_update_at(
                    &config.config.game_update,
                    clock.next_at,
                    true,
                )? != clock.next_at
                {
                    clock.next_at =
                        crate::maintenance::next_update_at(&config.config.game_update, now, true)?;
                    clock.pending_at = None;
                    clock.admission_error = None;
                }
            }
            if let Some(exemption) = self.todays_exemption(now)? {
                clock.pending_at = None;
                clock.admission_error = None;
                if clock.next_at <= now || exemption["day"] == day(clock.next_at)? {
                    let next =
                        crate::maintenance::next_update_at(&config.config.game_update, now, false)?;
                    clock.next_at = if exemption["day"] == day(next)? {
                        crate::maintenance::next_update_at(&config.config.game_update, next, false)?
                    } else {
                        next
                    };
                }
            } else if now >= clock.next_at {
                let next =
                    crate::maintenance::next_update_at(&config.config.game_update, now, false)?;
                clock.pending_at = Some(
                    next.checked_sub(86400)
                        .ok_or("maintenance timestamp underflow")?,
                );
                clock.next_at = next;
            }
            self.maintenance_pending = clock.pending_at.is_some()
                && clock.operation_id.is_none()
                && !self.maintenance_conflict(&[], &[], false);
            self.save_timer("game", &clock)?;
            if clock.pending_at.is_some()
                && clock.operation_id.is_none()
                && self.jobs.values().all(|job| job.is_recovering())
                && self.queries == 0
            {
                let due = clock.pending_at.unwrap();
                clock.admission_error = None;
                let outcome = self.maintenance_submit(
                    "game.update",
                    json!({"idempotency_key":format!("automatic-game:{due}"),"profiles":[]}),
                    crate::maintenance::Request::GameUpdate,
                    Some(("game", serde_json::to_value(&clock)?)),
                );
                if let Ok(ack) = outcome {
                    // The new-admission path saves this with the operation. For
                    // a lost-ACK duplicate this merely repairs the same pointer.
                    clock.operation_id = ack["operation_id"].as_str().map(str::to_owned);
                    clock.pending_at = None;
                    clock.admission_error = None;
                    self.save_timer("game", &clock)?;
                    self.maintenance_pending = false;
                } else if let Err(error) = outcome {
                    clock.admission_error = Some(serde_json::to_value(error)?);
                    self.save_timer("game", &clock)?;
                }
            }
        }
        self.schedule_game_resources(now)?;
        if config.config.cleanup.enabled && now >= self.automatic_started_at.saturating_add(60) {
            let mut clock = self.timer("cache")?.unwrap_or(Clock::new(
                None,
                self.automatic_started_at.saturating_add(60),
            ));
            self.finish_timer(&mut clock, false)?;
            if now >= clock.next_at
                && clock.operation_id.is_none()
                && !self.maintenance_pending
                && self.jobs.is_empty()
                && self.queries == 0
                && self.store.facts("game.resource.pending")?.is_empty()
            {
                let previous = clock.clone();
                clock.next_at = now.saturating_add(86400);
                clock.admission_error = None;
                let outcome = self.maintenance_submit(
                    "cache.clean",
                    json!({"idempotency_key":format!("automatic-cache:{}", day(now)?)}),
                    crate::maintenance::Request::CacheClean,
                    Some(("cache", serde_json::to_value(&clock)?)),
                );
                if let Ok(ack) = outcome {
                    clock.operation_id = ack["operation_id"].as_str().map(str::to_owned);
                    clock.admission_error = None;
                } else if let Err(error) = outcome {
                    clock = previous;
                    clock.next_at = now.saturating_add(60);
                    clock.admission_error = Some(serde_json::to_value(error)?);
                }
            }
            self.save_timer("cache", &clock)?;
        }
        Ok(())
    }
}
