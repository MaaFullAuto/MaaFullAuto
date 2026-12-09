//! Route control methods and build daemon and operation status views.
use super::configuration::config_edit_error;
use super::{Actor, Message};
use crate::daily;
use crate::protocol::{self, ApiError, Code, Reply, Request};
use planner_core::config::{self, Snapshot};
use planner_core::state::{Operation, Status};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::mpsc::SyncSender;

impl Actor {
    fn add_finalization(&self, view: &mut Value, worker_id: &str) {
        if let Some(state) = self
            .jobs
            .get(worker_id)
            .and_then(|job| job.finalization.as_ref())
        {
            view["finalization"] = json!({
                "reported_outcome": state.outcome,
                "termination_requested": state.termination_requested,
            });
        }
    }
    fn operation_view(&self, operation: &Operation) -> planner_core::Result<Value> {
        let mut view = self.store.operation_view(operation)?;
        let worker_id = view["result"]["attempt_id"]
            .as_str()
            .unwrap_or(&operation.id)
            .to_owned();
        self.add_finalization(&mut view, &worker_id);
        Ok(view)
    }
    // Status is polled by the WebUI and lifecycle client. Frozen plans and
    // archived outcomes belong to operation.get, never the liveness response.
    fn operation_summary(&self, operation: &Operation) -> planner_core::Result<Value> {
        let mut view = self.operation_view(operation)?;
        view["request"]["params"] = Value::Null;
        view["result"] = operation
            .result
            .as_ref()
            .and_then(|v| v.get("attempt_id"))
            .map(|id| json!({"attempt_id":id}))
            .unwrap_or(Value::Null);
        view["details_available"] = true.into();
        Ok(view)
    }
    fn methods(&self) -> Vec<&'static str> {
        protocol::advertised_methods(
            self.runtime.daily_available(),
            self.runtime.account_available(),
            self.maintenance_backend.is_some(),
        )
    }
    pub(super) fn rpc(&mut self, request: &Request, reply: SyncSender<Reply>) -> Option<Reply> {
        let result = (|| -> Reply {
            if request.request_id.is_empty() || request.request_id.len() > 200 {
                return Err(ApiError::new(
                    Code::InvalidRequest,
                    "request id and object params are required",
                ));
            }
            if request.method == "config.summary" {
                return self.config_summary(&request.params);
            }
            if !request.params.is_object() {
                return Err(ApiError::new(
                    Code::InvalidRequest,
                    "request id and object params are required",
                ));
            }
            if self.emulator_startup.is_some()
                && !matches!(
                    request.method.as_str(),
                    "daemon.status"
                        | "daemon.stop"
                        | "daemon.restart"
                        | "api.describe"
                        | "logs.list"
                        | "config.get"
                        | "integrations.get"
                        | "integrations.save"
                )
            {
                return Err(ApiError::new(Code::Busy, "MuMu startup is still running"));
            }
            match request.method.as_str() {
                "api.describe" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    Ok(json!({"protocol":1,"transport":"http+sse","methods":self.methods()}))
                }
                "integrations.get" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    Ok(self.integrations.summary())
                }
                "integrations.save" => {
                    if self.draining {
                        return Err(ApiError::new(Code::Unavailable, "daemon is draining"));
                    }
                    self.integrations.save(request.params.clone())
                }
                "daemon.status" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    let exemption = self.todays_exemption(self.runtime.now())?;
                    Ok(
                        json!({"pid":self.endpoint.pid,"started_at":self.endpoint.started_at,"generation":self.endpoint.generation,"draining":self.draining,"emulator_startup_pending":self.emulator_startup.is_some(),"config_valid":self.snapshot.is_some(),"revision":self.snapshot.as_ref().map(|s|&s.revision),"operations":self.store.current()?.iter().map(|o|self.operation_summary(o)).collect::<planner_core::Result<Vec<_>>>()?,"active_runs":self.jobs.values().filter_map(|job|job.active_run.as_ref()).collect::<Vec<_>>(),"capabilities":self.methods(),"web_url":self.options.web_address.map(|address| { let host = if address.ip().is_unspecified() { std::net::Ipv4Addr::LOCALHOST } else { *address.ip() }; format!("http://{host}:{}/maa-fullauto/webui/", address.port()) }),"maintenance_pending":self.maintenance_pending,"maintenance_timers":self.store.facts("maintenance.clock")?.into_iter().map(|(key,fact)|(key,fact.value)).collect::<BTreeMap<_,_>>(),"maintenance_exemption":exemption,"login_exemption":exemption,"daily_backend_available":self.runtime.daily_available(),"game_resources_pending":self.store.facts("game.resource.pending")?.into_iter().map(|(profile,fact)|(profile,fact.value)).collect::<BTreeMap<_,_>>()}),
                    )
                }
                "daemon.stop" | "daemon.restart" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        #[serde(default)]
                        force: bool,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    self.drain(p.force, request.method == "daemon.restart");
                    Ok(
                        json!({"accepted":true,"draining":true,"generation":self.endpoint.generation}),
                    )
                }
                "config.get" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    Ok({
                        let documents = self
                            .snapshot
                            .as_ref()
                            .map(|s| config::workspace::Documents::decode(&s.content))
                            .transpose()?;
                        let orphans = self
                            .snapshot
                            .as_ref()
                            .map(|s| self.store.orphan_profiles(s))
                            .transpose()?;
                        json!({"orphan_profiles":orphans,"config_path":self.options.config,"toml":documents.as_ref().map(|d|d.daemon.as_str()),"profiles":documents.as_ref().map(|d|&d.accounts),"revision":self.snapshot.as_ref().map(|s|&s.revision),"valid":self.snapshot.is_some(),"observed_revision":self.observed_revision})
                    })
                }
                "config.reload" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    let revision = self.reload_config()?;
                    Ok(json!({"valid":true,"revision":revision}))
                }
                "profile.save" | "profile.delete" | "settings.save" | "planning.save" => {
                    self.reconcile_config_edit()?;
                    let previous = self.config()?;
                    let save = crate::config_view::full_configuration_save(
                        previous,
                        &self.options.config,
                        &request.method,
                        &request.params,
                    )?;
                    let revision = previous.revision.clone();
                    let applied = if let Some((old, new)) = save.identity_change {
                        self.edit_profile(&save.snapshot.content, &revision, &old, new.as_deref())?
                    } else if !save.schedule_renames.is_empty() {
                        match self.store.rename_schedules(
                            &self.options.config,
                            &save.snapshot,
                            &revision,
                            &save.schedule_renames,
                        ) {
                            Ok(snapshot) => snapshot,
                            Err(error) => {
                                self.reconcile_config_edit()?;
                                return Err(error.into());
                            }
                        }
                    } else {
                        config::publish_source(
                            &self.options.config,
                            &save.snapshot.content,
                            Some(&revision),
                        )?
                    };
                    self.apply_config(applied);
                    self.snapshot_view(self.config()?)
                }
                "config.validate" | "config.replace" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        toml: String,
                        #[serde(default)]
                        profiles: Option<BTreeMap<String, String>>,
                        #[serde(default)]
                        expected_revision: Option<String>,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    if p.toml.len() > 2 * 1024 * 1024 {
                        return Err(ApiError::new(
                            Code::InvalidConfig,
                            "configuration exceeds size limit",
                        ));
                    }
                    let path = &self.options.config;
                    let revision = if request.method == "config.replace" {
                        self.reconcile_config_edit()?;
                        let applied = config::replace(
                            &self.options.config,
                            &p.toml,
                            p.profiles,
                            p.expected_revision.as_deref(),
                        )
                        .map_err(config_edit_error)?;
                        let revision = applied.revision.clone();
                        self.apply_config(applied);
                        revision
                    } else {
                        let documents =
                            config::workspace::Documents::for_files(path, &p.toml, p.profiles)
                                .map_err(config_edit_error)?;
                        Snapshot::from_documents(&documents, path)
                            .map_err(config_edit_error)?
                            .revision
                    };
                    Ok(json!({"valid":true,"revision":revision}))
                }
                "account.overview" | "account.history" => crate::account_view::query(
                    &self.store,
                    &request.method,
                    request.params.clone(),
                    &self.options.state_dir,
                ),
                "profile.list" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    Ok(serde_json::to_value(&self.config()?.config.profiles)
                        .map_err(|_| ApiError::new(Code::InternalError, "serialization failed"))?)
                }
                "emulator.list" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    if self.queries >= 4 {
                        return Err(ApiError::new(Code::Busy, "observation concurrency limit"));
                    }
                    let snapshot = self.config()?.clone();
                    let runtime = self.runtime.clone();
                    let sender = self.sender.clone();
                    self.queries += 1;
                    std::thread::spawn(move || {
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            runtime.emulators(&snapshot)
                        }))
                        .unwrap_or_else(|_| Err("observation worker panicked".into()))
                        .map_err(|_| ApiError::new(Code::Unavailable, "MuMu observation failed"));
                        let _ = sender.send(Message::QueryDone(reply, result));
                    });
                    Ok(Value::Null)
                }
                "operation.get" | "operation.find" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Get {
                        operation_id: String,
                    }
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Find {
                        idempotency_key: String,
                    }
                    let operation = if request.method == "operation.get" {
                        let p: Get = protocol::parse(request.params.clone())?;
                        self.store.get(&p.operation_id)?
                    } else {
                        let p: Find = protocol::parse(request.params.clone())?;
                        self.store.find(&p.idempotency_key)?
                    };
                    Ok(self
                        .operation_view(&operation.ok_or_else(|| {
                            ApiError::new(Code::NotFound, "operation not found")
                        })?)?)
                }
                "operation.list" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        after: Option<String>,
                        limit: Option<usize>,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let limit = p.limit.unwrap_or(100);
                    if limit > 100 {
                        return Err(ApiError::new(Code::InvalidRequest, "limit exceeds 100"));
                    }
                    Ok(json!(
                        self.store
                            .list(p.after.as_deref(), limit)?
                            .iter()
                            .map(|op| self.operation_view(op))
                            .collect::<planner_core::Result<Vec<_>>>()?
                    ))
                }
                "operation.cancel" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        operation_id: String,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let old = self
                        .store
                        .get(&p.operation_id)?
                        .ok_or_else(|| ApiError::new(Code::NotFound, "operation not found"))?;
                    let target = if old.status == Status::Queued
                        && daily::compose::cancel_operation(
                            &mut self.store,
                            &p.operation_id,
                            self.runtime.now(),
                        )
                        .map_err(|_| {
                            ApiError::new(Code::InternalError, "follow-up cancellation failed")
                        })? {
                        None
                    } else if matches!(old.request.action.as_str(), "daily.run" | "daily.retry") {
                        daily::cancel(&mut self.store, &p.operation_id, self.runtime.now())
                            .map_err(|_| {
                                ApiError::new(
                                    Code::Conflict,
                                    "daily cancellation requires known ownership",
                                )
                            })?
                    } else {
                        self.store.cancel(&p.operation_id)?;
                        Some(p.operation_id.clone())
                    };
                    let operation = self.store.get(&p.operation_id)?.unwrap();
                    self.cancel_job(target.as_deref());
                    self.store.event("operation", operation.notification())?;
                    Ok(self.store.operation_view(&operation)?)
                }
                "daily.stop" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        profile: String,
                        occurrence_id: String,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let target = daily::stop(
                        &mut self.store,
                        &p.profile,
                        &p.occurrence_id,
                        self.runtime.now(),
                    )?;
                    self.cancel_job(target.as_deref());
                    Ok(json!({"accepted": true}))
                }
                "logs.list" => crate::logging::query(&self.store, request.params.clone()),
                "event.list" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        after: Option<u64>,
                        limit: Option<usize>,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let limit = p.limit.unwrap_or(100);
                    if limit > 1000 {
                        return Err(ApiError::new(Code::InvalidRequest, "limit exceeds 1000"));
                    }
                    Ok(json!(self.store.events(p.after.unwrap_or(0), limit)?))
                }
                "alert.list" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        profile: Option<String>,
                        #[serde(default)]
                        active_only: bool,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let alerts: Vec<_> = self
                        .active_alerts
                        .values()
                        .filter(|value| {
                            (!p.active_only || value["active"] == true)
                                && p.profile.as_ref().is_none_or(|profile| {
                                    value["profile"].is_null()
                                        || value["profile"] == profile.as_str()
                                })
                        })
                        .cloned()
                        .collect();
                    Ok(json!(alerts))
                }
                "queue.get" => {
                    daily::queue::get_batch(&self.store, request.params.clone(), self.runtime.now())
                }
                "daily.override.set" => {
                    if self.draining {
                        return Err(ApiError::new(Code::Unavailable, "daemon is draining"));
                    }
                    let snapshot = self.config()?.clone();
                    daily::compose::set_override(
                        &mut self.store,
                        &snapshot,
                        &self.options.config,
                        request.params.clone(),
                        self.runtime.now(),
                    )
                }
                "daily.override.list" => daily::compose::list_overrides(
                    &self.store,
                    self.snapshot.as_ref(),
                    request.params.clone(),
                    self.runtime.now(),
                ),
                "daily.override.clear" => daily::compose::clear_override(
                    &mut self.store,
                    self.snapshot.as_ref(),
                    request.params.clone(),
                ),
                "daily.followup.list" => {
                    daily::compose::list_followups(&self.store, request.params.clone())
                }
                "daily.followup.cancel" => daily::compose::cancel_followup(
                    &mut self.store,
                    request.params.clone(),
                    self.runtime.now(),
                ),
                "queue.list" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    daily::queue::list_live(&self.store, self.runtime.now())
                }
                "queue.reorder" => daily::queue::reorder(
                    &mut self.store,
                    request.params.clone(),
                    self.runtime.now(),
                ),
                "queue.set_preemptible" => daily::queue::set_preemptible(
                    &mut self.store,
                    request.params.clone(),
                    self.runtime.now(),
                ),
                "queue.cancel_batch" => {
                    let (res, targets) = daily::queue::cancel_batch(
                        &mut self.store,
                        request.params.clone(),
                        self.runtime.now(),
                    )?;
                    for target in targets {
                        self.cancel_job(Some(&target));
                    }
                    Ok(res)
                }
                "skland.checkin.status" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    Ok(crate::skland_checkin::status_view(
                        &self.store,
                        self.snapshot.as_ref(),
                        self.runtime.now(),
                    )?)
                }
                "skland.checkin.set" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        enabled: bool,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let enabled = crate::skland_checkin::set_enabled(&mut self.store, p.enabled)?;
                    Ok(json!({ "enabled": enabled }))
                }
                "skland.checkin.run" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        #[serde(default)]
                        profile: Option<String>,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let now = self.runtime.now();
                    let snapshot = self.config()?.clone();
                    let targets: Vec<String> = match p.profile {
                        Some(name) => vec![name],
                        None => snapshot
                            .config
                            .profiles
                            .iter()
                            .filter(|prof| prof.enabled)
                            .map(|prof| prof.name.clone())
                            .collect(),
                    };
                    let mut started = Vec::new();
                    for name in targets {
                        if self.spawn_skland_checkin(&name, now) {
                            started.push(name);
                        }
                    }
                    Ok(json!({ "started": started }))
                }
                "arkgacha.upload.status" => {
                    let _: protocol::Empty = protocol::parse(request.params.clone())?;
                    Ok(crate::arkgacha::status_view(
                        &self.store,
                        self.snapshot.as_ref(),
                        self.runtime.now(),
                    )?)
                }
                "arkgacha.upload.set" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        enabled: bool,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let enabled = crate::arkgacha::set_enabled(&mut self.store, p.enabled)?;
                    Ok(json!({ "enabled": enabled }))
                }
                "arkgacha.upload.run" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct Params {
                        #[serde(default)]
                        profile: Option<String>,
                    }
                    let p: Params = protocol::parse(request.params.clone())?;
                    let now = self.runtime.now();
                    let snapshot = self.config()?.clone();
                    let targets: Vec<String> = match p.profile {
                        Some(name) => vec![name],
                        None => snapshot
                            .config
                            .profiles
                            .iter()
                            .filter(|prof| prof.enabled)
                            .map(|prof| prof.name.clone())
                            .collect(),
                    };
                    let mut started = Vec::new();
                    for name in targets {
                        if self.spawn_arkgacha_upload(&name, now) {
                            started.push(name);
                        }
                    }
                    Ok(json!({ "started": started }))
                }
                "queue.run" | "schedule.run" => {
                    let action = if request.method == "schedule.run" {
                        "schedule.run"
                    } else {
                        "queue.run"
                    };
                    if let Some(ack) = daily::ack_if_known(&self.store, action, &request.params)? {
                        return Ok(ack);
                    }
                    if self.draining || !self.runtime.daily_available() {
                        return Err(ApiError::new(
                            Code::Unavailable,
                            "queue execution unavailable",
                        ));
                    }
                    let snapshot = self.config()?.clone();
                    daily::queue::run_batch(
                        &mut self.store,
                        &snapshot,
                        &self.options.state_dir,
                        action,
                        request.params.clone(),
                        self.runtime.now(),
                    )
                }
                "daily.next" | "daily.status" | "daily.get" => {
                    let mut view = daily::query(
                        &self.store,
                        self.snapshot.as_ref(),
                        &request.method,
                        request.params.clone(),
                        self.runtime.now(),
                    )?;
                    let annotate = |row: &mut Value| {
                        if let Some(attempt) = row["attempt_id"].as_str().map(str::to_owned) {
                            self.add_finalization(row, &attempt);
                        }
                    };
                    if let Some(rows) = view.get_mut("occurrences").and_then(Value::as_array_mut) {
                        rows.iter_mut().for_each(annotate);
                    } else {
                        annotate(&mut view);
                    }
                    Ok(view)
                }
                "infrast.orundum.get" => {
                    #[derive(Deserialize)]
                    #[serde(deny_unknown_fields)]
                    struct P {
                        profile: String,
                    }
                    let p: P = protocol::parse(request.params.clone())?;
                    Ok(
                        json!({"profile":p.profile,"intent":daily::intent(&self.store,&p.profile).map_err(|_|ApiError::new(Code::InternalError,"intent state unavailable"))?,"observation_fence":self.store.fact("daily.observation",&p.profile)?.map(|f|f.value)}),
                    )
                }
                "daily.pause"
                | "daily.skip"
                | "daily.retry_now"
                | "daily.postpone"
                | "daily.run"
                | "daily.retry"
                | "infrast.orundum.request" => {
                    if let Some(ack) =
                        daily::ack_if_known(&self.store, &request.method, &request.params)?
                    {
                        return Ok(ack);
                    }
                    let snapshot = self.config()?.clone();
                    daily::control(
                        &mut self.store,
                        &snapshot,
                        &self.options.config,
                        &self.options.state_dir,
                        &request.method,
                        request.params.clone(),
                        self.runtime.now(),
                        self.draining,
                        self.runtime.daily_available(),
                    )
                }
                "execution.run" => self.execute(protocol::parse(request.params.clone())?),
                "account.context.fetch" => self.account(request.params.clone()),
                method if protocol::MAINTENANCE_METHODS.contains(&method) => {
                    self.maintenance_request(method, request.params.clone())
                }
                _ => Err(ApiError::new(Code::NotFound, "method is not implemented")),
            }
        })();
        if request.method == "emulator.list" && matches!(result, Ok(Value::Null)) {
            None
        } else {
            Some(result)
        }
    }
}
