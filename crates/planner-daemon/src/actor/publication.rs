//! Publish durable events, logs and active daemon alerts.
use super::Actor;
use crate::Result;
use planner_core::config::{self};
use planner_core::state::{Operation, Status};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::mpsc::TrySendError;

impl Actor {
    fn notify_log_subscribers(&mut self) {
        self.log_subscribers
            .retain(|_, sender| !matches!(sender.try_send(()), Err(TrySendError::Disconnected(_))));
    }

    pub(super) fn publish(&mut self) {
        let seq = self.store.log_sequence().unwrap_or(self.last_log);
        if seq != self.last_log {
            self.last_log = seq;
            self.notify_log_subscribers();
        }
        let mut outgoing = self.store.events(self.last_event, 1000).unwrap_or_default();
        if let Some(event) = outgoing.last() {
            self.last_event = event.sequence;
        }
        outgoing.extend(self.store.take_alerts());
        for event in outgoing {
            self.integrations.publish(&event);
            self.subscribers.retain(|_, (sender, alive)| {
                if !alive.load(Ordering::Acquire) {
                    return false;
                }
                match sender.try_send(event.clone()) {
                    Ok(()) => true,
                    Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
                }
            });
        }
    }
    pub(super) fn sync_alerts(&mut self) -> Result<()> {
        let mut desired = BTreeMap::new();
        if self
            .snapshot
            .as_ref()
            .is_none_or(|active| self.observed_revision.as_ref() != Some(&active.revision))
        {
            desired.insert(
                "configuration".to_owned(),
                json!({"kind":"configuration_invalid","profile":null}),
            );
        }
        for operation in self.store.current()? {
            if self.jobs.get(&operation.id).is_some_and(|job| {
                job.startup_stalled && !job.is_recovering() && !job.cancel.is_cancelled()
            }) {
                desired.insert(format!("startup:{}", operation.id), json!({
                    "kind":"startup_stalled","operation_id":operation.id,"profile":operation.request.profile
                }));
            }
            if self
                .jobs
                .get(&operation.id)
                .is_some_and(|job| job.mumu_identity_unavailable && job.worker.is_some())
            {
                let (key, alert) = mumu_identity_alert(&operation);
                desired.insert(key, alert);
            }
            if operation.status == Status::RecoveryRequired {
                desired.insert(format!("operation:{}",operation.id),json!({"kind":"recovery_required","operation_id":operation.id,"profile":operation.request.profile}));
            }
            if self
                .jobs
                .get(&operation.id)
                .and_then(|job| job.finalization.as_ref())
                .is_some_and(|state| state.termination_requested)
            {
                desired.insert(format!("executor-exit:{}", operation.id), json!({
                    "kind":"executor_exit_stalled","operation_id":operation.id,"profile":operation.request.profile
                }));
            }
            if operation.status.terminal() {
                desired.insert(format!("publication:{}",operation.id),json!({"kind":"terminal_publication_pending","operation_id":operation.id,"profile":operation.request.profile}));
            }
        }
        for (profile, fact) in self.store.facts("game.resource.pending")? {
            desired.insert(format!("resources:{profile}"),json!({"kind":"game_resources_pending","profile":profile,"target":fact.value["target"]}));
        }
        for (key, fact) in self.store.facts("maintenance.clock")? {
            if !fact.value["admission_error"].is_null() {
                desired.insert(format!("automatic-admission:{key}"),json!({"kind":"automatic_maintenance_admission_failed","profile":null,"maintenance":key,"error":fact.value["admission_error"]}));
            }
            if fact.value["last_status"]
                .as_str()
                .is_some_and(|status| status != "succeeded")
            {
                desired.insert(format!("automatic:{key}"),json!({"kind":"automatic_maintenance_failed","profile":null,"maintenance":key,"operation_id":fact.value["last_operation_id"]}));
            }
        }
        for (profile, fact) in self.store.facts("daily.issues")? {
            if let Some(issues) = fact.value["issues"].as_array() {
                for issue in issues {
                    let identity = json!([issue["kind"], issue["owners"]]);
                    let key = config::revision(&serde_json::to_vec(&identity)?);
                    desired.insert(format!("daily:{profile}:{key}"),json!({"kind":"daily_preparation_issue","profile":profile,"occurrence_id":fact.value["occurrence_id"],"diagnostic":issue}));
                }
            }
        }
        let today = crate::skland_checkin::shanghai_day(self.runtime.now());
        for (profile, fact) in self.store.facts(crate::skland_checkin::NAMESPACE)? {
            if fact.value["day"].as_str() == Some(today.as_str())
                && fact.value["status"].as_str() == Some("failed")
            {
                desired.insert(
                    format!("skland-checkin:{profile}"),
                    json!({
                        "kind": "skland_checkin_failed",
                        "profile": profile,
                        "reason": fact.value["error"].as_str().unwrap_or("森空岛签到失败"),
                    }),
                );
            }
        }
        for (profile, fact) in self.store.facts(crate::arkgacha::NAMESPACE)? {
            if fact.value["day"].as_str() == Some(today.as_str())
                && fact.value["status"].as_str() == Some("failed")
            {
                desired.insert(
                    format!("arkgacha:{profile}"),
                    json!({
                        "kind": "arkgacha_upload_failed",
                        "profile": profile,
                        "reason": fact.value["error"].as_str().unwrap_or("ArkGacha 寻访记录上传失败"),
                    }),
                );
            }
        }
        let now = self.runtime.now();
        for (key, previous) in &self.active_alerts {
            if !desired.contains_key(key) {
                let mut resolved = previous.clone();
                resolved["active"] = json!(false);
                resolved["changed_at"] = json!(now);
                self.store.event("alert", resolved)?;
            }
        }
        for (key, value) in &mut desired {
            let previous = self.active_alerts.get(key);
            let changed = previous.is_none_or(|old| {
                value
                    .as_object()
                    .unwrap()
                    .iter()
                    .any(|(field, v)| old.get(field) != Some(v))
            });
            value["id"] = json!(key);
            value["active"] = json!(true);
            value["first_seen_at"] =
                previous.map_or(json!(now), |old| old["first_seen_at"].clone());
            value["changed_at"] = if changed {
                json!(now)
            } else {
                previous.unwrap()["changed_at"].clone()
            };
            if changed {
                self.store.event("alert", value.clone())?;
            }
        }
        self.active_alerts = desired;
        Ok(())
    }
}

fn mumu_identity_alert(operation: &Operation) -> (String, Value) {
    (
        format!("mumu-identity:{}", operation.id),
        json!({
            "kind":"mumu_identity_unavailable",
            "operation_id":operation.id,
            "profile":operation.request.profile,
        }),
    )
}
