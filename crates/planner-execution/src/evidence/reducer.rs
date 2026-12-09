use super::summarize::{rect, summarize};
use super::*;
pub(super) fn leaf(name: &str) -> &str {
    name.rsplit('@').next().unwrap_or(name)
}
fn strings(value: Option<&Value>) -> Vec<&str> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}
pub(super) fn observed_seconds(reference: &EvidenceRef) -> i64 {
    i64::try_from(reference.observed_at_ms / 1000).unwrap_or(i64::MAX)
}
#[derive(Default)]
pub struct Reducer {
    capabilities: CoreCapabilities,
    tasks: BTreeMap<i32, TaskObservation>,
    active: BTreeMap<i32, i64>,
    pub connection_failure: Option<EvidenceRef>,
    pub disconnected: Option<EvidenceRef>,
    pub unknown_task_callbacks: u64,
    pub journal_incomplete: bool,
}
impl Reducer {
    pub fn new(capabilities: CoreCapabilities) -> Self {
        Self {
            capabilities,
            ..Self::default()
        }
    }

    pub fn register(&mut self, registration: Registration) -> Result<()> {
        if registration.task_id <= 0
            || registration.business_id.is_empty()
            || registration.core_type.is_empty()
            || self.tasks.contains_key(&registration.task_id)
        {
            return Err(invalid(
                "Core task registration identity is invalid or duplicated",
            ));
        }
        if registration.goal.shard_recipe().is_some() && registration.core_type != "Infrast" {
            return Err(invalid("explicit recipe requires Infrast"));
        }
        if let TaskGoal::Production { intent } = &registration.goal {
            let actual: std::collections::BTreeSet<_> = intent
                .targets
                .iter()
                .map(|t| (t.facility.as_str(), t.index))
                .collect();
            let expected: std::collections::BTreeSet<_> = (0..4)
                .map(|i| ("Mfg", i))
                .chain((0..2).map(|i| ("Trade", i)))
                .collect();
            let counts = |facility: &str| {
                let mut values = BTreeMap::new();
                for target in &intent.targets {
                    if target.facility == facility {
                        *values.entry(target.product.as_str()).or_insert(0) += 1;
                    }
                }
                values
            };
            if registration.core_type != "Infrast"
                || intent.intent_id.is_empty()
                || intent.business_id != registration.business_id
                || intent.targets.len() != 6
                || actual != expected
                || counts("Mfg") != BTreeMap::from([("shard", 1), ("gold", 2), ("record", 1)])
                || counts("Trade") != BTreeMap::from([("money", 1), ("orundum", 1)])
            {
                return Err(invalid(
                    "production intent must bind one exact six-room 243 Infrast business",
                ));
            }
        }
        let copilot = match &registration.goal {
            TaskGoal::Copilot { entries } | TaskGoal::ReopenCopilot { entries, .. } => {
                if let TaskGoal::ReopenCopilot { window, .. } = registration.goal
                    && window.0 >= window.1
                {
                    return Err(invalid("invalid rerun battle window"));
                }
                let mut ids = std::collections::BTreeSet::new();
                for entry in entries {
                    if !ids.insert(entry.entry_id)
                        || entry.filename.is_empty()
                        || entry.script_stage_id.is_empty()
                    {
                        return Err(invalid("Copilot entry mapping incomplete or duplicate"));
                    }
                }
                entries
                    .iter()
                    .map(|entry| CopilotObservation::new(entry, false))
                    .collect()
            }
            TaskGoal::SingleCopilot { entry } => vec![CopilotObservation::new(entry, true)],
            TaskGoal::Reward { marker } => {
                marker.validate()?;
                vec![]
            }
            TaskGoal::ReopenProxy {
                activity_id,
                stage_id,
                code,
                window,
            } if registration.core_type != "Fight"
                || [activity_id, stage_id, code].iter().any(|s| s.is_empty())
                || window.0 >= window.1 =>
            {
                return Err(invalid("invalid confirmed reopen proxy target"));
            }
            _ => vec![],
        };
        self.tasks.insert(
            registration.task_id,
            TaskObservation {
                registration,
                chain: ChainStatus::Queued,
                started: false,
                login_started: None,
                login_completed: None,
                evidence: vec![],
                nodes: vec![],
                extras: vec![],
                last_infrast_room_attempt_line: None,
                subtask_errors: 0,
                copilot,
                reward_page: false,
                reward_controls: false,
                reward_claimed: false,
                reward_outcome: RewardOutcome::Unknown,
                claim_roi: None,
                shop: Default::default(),
                production: BTreeMap::new(),
                production_confirmed: None,
                weekly: None,
                annihilation_reason: None,
            },
        );
        Ok(())
    }
    pub fn result_for_task(&self, id: i32) -> Option<BusinessResult> {
        self.tasks.get(&id).map(|state| summarize(state).0)
    }
    pub fn task(&self, id: i32) -> Option<&TaskObservation> {
        self.tasks.get(&id)
    }
    pub fn tasks(&self) -> impl Iterator<Item = &TaskObservation> {
        self.tasks.values()
    }
    pub fn consume(&mut self, event: &CallbackEvent, reference: EvidenceRef) -> Result<()> {
        let payload = &event.payload;
        if !payload.is_object() {
            return Err(invalid("callback payload is not an object"));
        }
        let message = event.message;
        if matches!(message, 0 | 1) || planner_runtime::core::is_adb_disconnect(message, payload) {
            self.connection_failure.get_or_insert(reference.clone());
        }
        let Some(mut id) = payload
            .get("taskid")
            .and_then(Value::as_i64)
            .and_then(|id| i32::try_from(id).ok())
        else {
            return Ok(());
        };
        // MaaCore StartUp's nested ProcessTask may retain its default ID 0.
        // Bind only subtask milestones within one already-running StartUp;
        // zero-ID chain events and unrelated/ambiguous tasks remain unbound.
        if id == 0
            && matches!(message, 20001 | 20002)
            && payload["taskchain"] == "StartUp"
            && payload["subtask"] == "ProcessTask"
        {
            let mut active = self.tasks.iter().filter(|(_, state)| {
                state.started
                    && state.chain == ChainStatus::Running
                    && state.registration.core_type == "StartUp"
            });
            if let Some((&registered_id, _)) = active.next()
                && active.next().is_none()
            {
                id = registered_id;
            }
        }
        let Some(state) = self.tasks.get_mut(&id) else {
            self.unknown_task_callbacks += 1;
            return Ok(());
        };
        let chain = payload.get("taskchain").and_then(Value::as_str);
        if chain != Some(&state.registration.core_type) {
            return Ok(());
        }
        let details = payload
            .get("details")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let process = payload["subtask"] == "ProcessTask";
        let node = process_task_name(payload);
        if state.started
            && state.registration.core_type == "StartUp"
            && message == 20003
            && payload["what"] == "StartUpStage"
            && matches!(
                details["stage"].as_str(),
                Some("start_game" | "login_navigation" | "restart_game")
            )
            && state.login_completed.is_none()
        {
            state.login_started.get_or_insert(reference.clone());
        }
        if process
            && state.started
            && state.registration.core_type == "StartUp"
            && let Some(name) = node
        {
            let name = leaf(name);
            if message == 20001
                && matches!(
                    name,
                    "GameStart" | "StartToWakeUp" | "StartToWakeUpOCR" | "StartLoginBServer"
                )
                && state.login_completed.is_none()
                && (!self.capabilities.patched_core || state.login_started.is_none())
            {
                state.login_started = Some(reference.clone());
            }
            if message == 20002
                && matches!(
                    name,
                    "StartUp" | "StartAtHome" | "Home" | "ToggleSettingsMenu" | "StartWithSanity"
                )
                && state.login_started.is_some()
                && state.login_completed.is_none()
            {
                state.login_completed = Some(reference.clone());
            }
        }
        if planner_runtime::core::is_game_disconnect(message, payload) {
            self.disconnected.get_or_insert(reference.clone());
            state.chain = ChainStatus::Error;
            state.evidence.push(reference.clone());
        }
        match message {
            10001 if state.chain == ChainStatus::Queued => {
                state.started = true;
                state.chain = ChainStatus::Running;
                state.evidence.push(reference.clone());
            }
            10002 if state.chain == ChainStatus::Running => {
                state.chain = ChainStatus::Completed;
                state.evidence.push(reference.clone());
            }
            10000 => {
                state.chain = ChainStatus::Error;
                state.evidence.push(reference.clone());
            }
            10004 if !matches!(state.chain, ChainStatus::Completed | ChainStatus::Error) => {
                state.chain = ChainStatus::Stopped;
                state.evidence.push(reference.clone());
            }
            20000 => state.subtask_errors += 1,
            _ => {}
        }
        if state.registration.core_type == "Infrast"
            && state.chain == ChainStatus::Running
            && (message == 20001 && process && node.map(leaf) == Some("InfrastDormConfirmButton")
                || message == 20003 && payload["what"] == "CustomInfrastRoomOperators")
        {
            state.last_infrast_room_attempt_line = Some(reference.line);
        }
        if process
            && message == 20002
            && let Some(name) = node
        {
            state.nodes.push(NodeObservation {
                node: name.to_owned(),
                reference: reference.clone(),
                result: details.get("result").filter(|v| v.is_object()).cloned(),
            });
        }
        if message == 20003
            && let Some(what) = payload.get("what").and_then(Value::as_str)
        {
            state.extras.push(ExtraObservation {
                subtask: payload["subtask"].as_str().unwrap_or_default().into(),
                what: what.into(),
                details: details.clone(),
                reference: reference.clone(),
            });
        }
        if state.registration.core_type == "Copilot" {
            if message == 20003 && payload["what"] == "CopilotListLoadTaskFileSuccess" {
                let entry_id = details["id"].as_i64();
                let matched = entry_id.and_then(|entry_id| {
                    state
                        .copilot
                        .iter_mut()
                        .find(|e| e.entry.entry_id == entry_id)
                });
                if let Some(entry) = matched.filter(|e| {
                    details["file_name"].as_str() == Some(&e.entry.filename)
                        && details["stage_name"].as_str() == Some(&e.entry.script_stage_id)
                }) {
                    entry.loaded = true;
                    entry.reason = "no_settlement_evidence".into();
                    entry.evidence.push(reference.clone());
                    self.active.insert(id, entry.entry.entry_id);
                } else {
                    self.active.remove(&id);
                }
                return Ok(());
            }
            let entry = match &state.registration.goal {
                TaskGoal::SingleCopilot { .. } => state.copilot.first_mut(),
                _ => self.active.get(&id).and_then(|entry_id| {
                    state
                        .copilot
                        .iter_mut()
                        .find(|entry| entry.entry.entry_id == *entry_id)
                }),
            };
            if let Some(entry) = entry {
                if message == 20003 && payload["what"] == "CopilotBattleResult" {
                    entry.observe_battle(&details, &reference);
                } else if message == 20003 && payload["what"] == "CopilotAutoRestart" {
                    entry.auto_restart.push(details.clone());
                    entry.evidence.push(reference.clone());
                } else if !self.capabilities.copilot_battle_result()
                    && entry.attempts.is_empty()
                    && process
                    && strings(payload.get("first"))
                        .iter()
                        .any(|name| name.ends_with("@WaitUntilEndOfAction"))
                {
                    let name = node.map(leaf).unwrap_or("");
                    let settle =
                        if matches!(state.registration.goal, TaskGoal::ReopenCopilot { .. }) {
                            name == if entry.entry.is_raid {
                                "StageDrops-Stars-Adverse"
                            } else {
                                "StageDrops-Stars-3"
                            }
                        } else {
                            matches!(name, "StageDrops-Stars-3" | "StageDrops-Stars-Adverse")
                        };
                    let outcome = if message == 20002 && settle {
                        Some((BusinessStatus::Succeeded, "settlement_stars"))
                    } else if matches!(message, 20001 | 20002) && name == "FightMissionFailed" {
                        Some((BusinessStatus::Failed, "battle_failed"))
                    } else {
                        None
                    };
                    if let Some((outcome, reason)) = outcome
                        && entry.outcome != BusinessStatus::Succeeded
                    {
                        entry.outcome = outcome;
                        entry.reason = reason.into();
                        entry.evidence.push(reference.clone());
                    }
                }
            }
        }
        match &state.registration.goal {
            TaskGoal::Reward { marker }
                if state.registration.core_type == "Custom" && process && message == 20002 =>
            {
                let name = node.map(leaf).unwrap_or("");
                if node.is_some_and(|n| {
                    n.contains('@') && !n.starts_with(&format!("{}@", marker.navigation))
                }) {
                    return Ok(());
                }
                if name == "MissionReady" {
                    state.reward_page = true;
                }
                if matches!(name, "MissionControls" | "CachedControls") && state.reward_page {
                    state.reward_controls = true;
                }
                if matches!(
                    name,
                    "MissionControls" | "CachedControls" | "Claim" | "CachedClaim"
                ) && state.reward_controls
                    && let Some(result) = details.get("result")
                    && let Some(text) = result["text"].as_str()
                    && let Some(roi) = rect(result.get("rect"))
                {
                    state.claim_roi = roi_from_match(text, roi);
                }
                if name == "NoClaim" && state.reward_page && !state.reward_claimed {
                    state.reward_outcome = RewardOutcome::NoClaim;
                    state.reward_controls = true;
                }
                if matches!(name, "Claim" | "CachedClaim") && state.reward_controls {
                    state.reward_claimed = true;
                }
                if state.reward_outcome != RewardOutcome::Collected {
                    match name {
                        "Received" if state.reward_controls && state.reward_claimed => {
                            state.reward_outcome = RewardOutcome::Collected
                        }
                        "Locked" if state.reward_page => {
                            state.reward_outcome = RewardOutcome::Locked
                        }
                        "Incomplete" if state.reward_controls => {
                            state.reward_outcome = RewardOutcome::Incomplete
                        }
                        _ => {}
                    }
                }
            }
            TaskGoal::Shop { .. }
                if state.registration.core_type == "Custom"
                    && (state.started || matches!(message, 10000 | 20000)) =>
            {
                state.shop.consume(message, payload, &reference);
            }
            TaskGoal::Production { intent }
                if state.registration.core_type == "Infrast" && message == 20003 =>
            {
                if let (Some(facility), Some(index), Some(what)) = (
                    details["facility"].as_str(),
                    details["index"]
                        .as_u64()
                        .and_then(|n| usize::try_from(n).ok()),
                    payload["what"].as_str(),
                ) && intent
                    .targets
                    .iter()
                    .any(|t| t.facility == facility && t.index == index)
                {
                    let key = (facility.to_string(), index);
                    if what == "ProductChangeFail" {
                        state.production.remove(&key);
                    } else if matches!(what, "ProductOfFacility" | "ProductChanged") {
                        let product = match details["product"].as_str() {
                            Some("CombatRecord" | "MiddleBattleRecord") => "record",
                            Some("PureGold") => "gold",
                            Some("OriginStone" | "OriginiumShard") => "shard",
                            Some("Money") => "money",
                            Some("SyntheticJade") => "orundum",
                            _ => "unknown",
                        };
                        state
                            .production
                            .insert(key, (product.into(), reference.clone()));
                        if state.production_confirmed.is_none()
                            && intent.targets.iter().all(|t| {
                                state
                                    .production
                                    .get(&(t.facility.clone(), t.index))
                                    .is_some_and(|(p, _)| p == &t.product)
                            })
                        {
                            state.production_confirmed = Some(
                                intent
                                    .targets
                                    .iter()
                                    .map(|t| {
                                        state.production[&(t.facility.clone(), t.index)].1.clone()
                                    })
                                    .collect(),
                            );
                        }
                    }
                }
            }
            TaskGoal::Annihilation { .. } => {
                if state.registration.core_type == "Fight"
                    && matches!(message, 20001 | 20002)
                    && node.map(leaf) == Some("UnableToAgent2")
                    && state.weekly.is_none()
                {
                    state.annihilation_reason = Some(("no_auto_deploy".into(), reference.clone()));
                }
                if state.registration.core_type == "Fight"
                    && message == 20003
                    && payload["what"] == "StageDrops"
                    && let Some(quota) = details["annihilation_weekly_process"]
                        .as_array()
                        .filter(|v| v.len() == 2)
                    && let (Some(current), Some(total)) = (quota[0].as_u64(), quota[1].as_u64())
                    && total > 0
                    && current <= total
                {
                    state.weekly = Some((current, total, reference.clone()));
                }
                if process && message == 20002 {
                    let reason = match node.map(leaf) {
                        Some("NoProxy") => Some("no_auto_deploy"),
                        Some("OrdinaryProxy" | "Unavailable") => Some("delegation_unavailable"),
                        Some("InsufficientSanity") => Some("insufficient_sanity"),
                        Some("Limit") => Some("attempt_limit"),
                        Some("Uncertain") => Some("recognition_failed"),
                        _ => None,
                    };
                    if let Some(reason) = reason {
                        state.annihilation_reason = Some((reason.into(), reference.clone()));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub fn finish(
        &self,
        attempt_id: &str,
        status: ExecutionStatus,
        reason: Option<String>,
        logs: Vec<String>,
    ) -> ExecutionOutcome {
        let mut ledger = vec![];
        let mut grouped: BTreeMap<String, BusinessResult> = BTreeMap::new();
        let mut interrupted = vec![];
        for state in self.tasks.values() {
            let (mut result, events) = summarize(state);
            ledger.extend(events);
            let task_disconnected = self.disconnected.as_ref().is_some_and(|r| {
                state
                    .evidence
                    .iter()
                    .any(|e| e.log == r.log && e.line == r.line)
            });
            if task_disconnected
                || ((self.disconnected.is_some() || self.connection_failure.is_some())
                    && matches!(
                        result.status,
                        BusinessStatus::Queued | BusinessStatus::Running
                    ))
            {
                result.status = BusinessStatus::Unknown;
                result.reason = "connection_lost_before_business_evidence".into();
            }
            if matches!(
                result.status,
                BusinessStatus::Unknown | BusinessStatus::Running | BusinessStatus::Queued
            ) && matches!(
                status,
                ExecutionStatus::Cancelled
                    | ExecutionStatus::TimedOut
                    | ExecutionStatus::Disconnected
                    | ExecutionStatus::RecoveryRequired
            ) {
                interrupted.push(result.id.clone());
                result.status = BusinessStatus::Unknown;
                result.reason = "interrupted_without_terminal_business_evidence".into();
            }
            grouped
                .entry(result.id.clone())
                .and_modify(|previous| {
                    previous.task_ids.extend(&result.task_ids);
                    previous.evidence.extend(result.evidence.clone());
                    if rank(result.status) > rank(previous.status) {
                        previous.status = result.status;
                        previous.reason = result.reason.clone();
                    }
                })
                .or_insert(result);
        }
        ExecutionOutcome {
            attempt_id: attempt_id.into(),
            status,
            businesses: grouped.into_values().collect(),
            ledger,
            callback_logs: logs,
            interrupted_businesses: interrupted,
            reason,
        }
    }
}
fn rank(s: BusinessStatus) -> u8 {
    match s {
        BusinessStatus::Failed => 6,
        BusinessStatus::Unknown => 5,
        BusinessStatus::Running => 4,
        BusinessStatus::Queued => 3,
        BusinessStatus::Cancelled => 2,
        BusinessStatus::Skipped => 1,
        BusinessStatus::Succeeded => 0,
    }
}
