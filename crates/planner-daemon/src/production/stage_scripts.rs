use super::CopilotSource;
use crate::Result;
use planner_execution::{
    request::ExecutorRequest,
    worker::{Query, Reply, Response},
};
use planner_planning::clearance::{ClearancePlan, TargetKind};
use planner_planning::copilot::{CREATOR_ID, Script, resolve_formation, script_modes};
use planner_planning::rescue::RescueContext;
use planner_runtime::cancellation::Cancellation;
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::{
    Arc,
    mpsc::{Receiver, TryRecvError, channel},
};

impl CopilotSource<'_> {
    /// Search the approved public author by catalog stage ID, never by display code.
    pub fn reopen_script(
        &mut self,
        stage: &str,
        raid: bool,
        owned: &dyn planner_planning::copilot::OperatorEligibility,
    ) -> Result<Option<(Script, u8)>> {
        self.stage_script(stage, Some(raid), owned)
    }
    pub fn rescue_script(
        &mut self,
        stage: &str,
        owned: &dyn planner_planning::copilot::OperatorEligibility,
    ) -> Result<Option<Script>> {
        if !stage
            .strip_prefix("camp_r_")
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("invalid frozen rescue stage".into());
        }
        Ok(self
            .stage_script(stage, None, owned)?
            .map(|(script, _)| script))
    }

    /// Search `prts.maa.plus` for an `SSS` copilot matching `stage_name` that can be fielded
    /// with `roster` and `tool_men` (preferring `CREATOR_ID` / 萨拉托加, then highest views).
    pub fn sss_script(
        &mut self,
        stage_name: &str,
        tool_men: &std::collections::BTreeMap<
            String,
            Vec<planner_core::config::workspace::SssCandidate>,
        >,
        roster: &planner_planning::copilot::OperatorRoster,
    ) -> Result<Option<Script>> {
        let stage_name = stage_name.trim();
        if stage_name.is_empty() || stage_name.len() > 160 {
            return Err("invalid SSS stage name".into());
        }
        let encoded: String = stage_name
            .as_bytes()
            .iter()
            .map(|b| format!("%{b:02X}"))
            .collect();
        let result = self.request(
            &format!("/copilot/query?page=1&limit=20&document={encoded}&desc=true"),
            None,
        )?;
        let rows = result["data"]
            .as_array()
            .ok_or("SSS script search rows missing")?;
        let approved_author = |value: &Value| {
            value.as_str() == Some(CREATOR_ID) || value.as_u64() == CREATOR_ID.parse::<u64>().ok()
        };
        let mut candidates: Vec<(bool, u64, u64, Value)> = Vec::new();
        for row in rows {
            let Some(id) = row["id"].as_u64().filter(|id| *id != 0) else {
                continue;
            };
            let Some(raw) = row["content"].as_str() else {
                continue;
            };
            let Ok(doc) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            if doc["type"].as_str() != Some("SSS")
                || doc["stage_name"].as_str().map(str::trim) != Some(stage_name)
            {
                continue;
            }
            let preferred = approved_author(&row["uploader_id"]);
            let views = row["views"].as_u64().unwrap_or(0);
            candidates.push((preferred, views, id, doc));
        }
        candidates.sort_by_key(|a| std::cmp::Reverse((a.0, a.1, a.2)));
        for (_, _, id, doc) in candidates {
            if planner_planning::sss::navigation(&doc, "check").is_ok()
                && planner_planning::sss::select_operators(&doc, tool_men, roster).is_ok()
            {
                return Ok(Some(Script { id, document: doc }));
            }
        }
        Ok(None)
    }
    pub(super) fn stage_script(
        &mut self,
        stage: &str,
        raid: Option<bool>,
        owned: &dyn planner_planning::copilot::OperatorEligibility,
    ) -> Result<Option<(Script, u8)>> {
        if stage.is_empty()
            || stage.len() > 160
            || !stage
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err("invalid frozen stage ID".into());
        }
        let operator_budget = 0;
        let matches_mode = |doc: &Value| {
            doc["stage_name"].as_str() == Some(stage)
                && raid
                    .is_none_or(|raid| script_modes(doc).is_ok_and(|modes| modes.contains(&raid)))
        };
        let approved_author = |value: &Value| {
            value.as_str() == Some(CREATOR_ID) || value.as_u64() == CREATOR_ID.parse::<u64>().ok()
        };
        let mut seen = BTreeSet::new();
        for page in 1..=20 {
            let result = self.request(
                &format!("/copilot/query?page={page}&limit=50&levelKeyword={stage}&uploaderId={CREATOR_ID}&desc=true"),
                None,
            )?;
            let rows = result["data"]
                .as_array()
                .ok_or("stage script search rows missing")?;
            let more = result["has_next"]
                .as_bool()
                .ok_or("stage script search page flag missing")?;
            if rows.len() > 50 || more && rows.is_empty() {
                return Err("invalid stage script search page size".into());
            }
            for row in rows {
                let id = row["id"]
                    .as_u64()
                    .filter(|id| *id != 0)
                    .ok_or("invalid reopen script identity")?;
                if !seen.insert(id) || !approved_author(&row["uploader_id"]) {
                    return Err("invalid stage script search identity or author".into());
                }
                if row["available"] != true {
                    continue;
                }
                let preview: Value = serde_json::from_str(
                    row["content"]
                        .as_str()
                        .ok_or("stage script search preview missing")?,
                )?;
                if !matches_mode(&preview)
                    || (raid.is_some()
                        && resolve_formation(&preview, owned, operator_budget).is_err())
                {
                    continue;
                }
                let body = self.request(&format!("/copilot/get/{id}"), None)?;
                if body["id"].as_u64() != Some(id)
                    || !approved_author(&body["uploader_id"])
                    || body["available"] != true
                {
                    continue;
                }
                let document: Value = serde_json::from_str(
                    body["content"]
                        .as_str()
                        .ok_or("reopen script body missing")?,
                )?;
                if !matches_mode(&document) {
                    continue;
                }
                let Ok(formation) = resolve_formation(&document, owned, operator_budget) else {
                    continue;
                };
                let script = Script {
                    id,
                    document: formation.document,
                };
                script.validate()?;
                return Ok(Some((script, u8::from(!formation.missing.is_empty()))));
            }
            if !more {
                return Ok(None);
            }
        }
        Err("stage script search pagination exceeds 20 pages".into())
    }
}

type ScriptReply = Option<(Script, u8)>;
pub(super) struct Broker {
    reopen: Option<ClearancePlan>,
    rescue: Option<RescueContext>,
    attempt: String,
    handled: BTreeSet<usize>,
    active: Option<(Query, Receiver<ScriptReply>)>,
    cancelled: Arc<Cancellation>,
}

impl Broker {
    pub(super) fn for_request(request: &ExecutorRequest) -> Option<Self> {
        let plan = &request.prepared.admitted.plan;
        let reopen = plan
            .clearance
            .as_ref()
            .filter(|p| p.reopen_operators.is_some())
            .cloned();
        let rescue = plan
            .annihilation_rescue
            .clone()
            .filter(|_| request.dynamic.rescue_on_demand);
        if reopen.is_none() && rescue.is_none() {
            return None;
        }
        Some(Self {
            reopen,
            rescue,
            attempt: request.spec.attempt_id.clone(),
            handled: BTreeSet::new(),
            active: None,
            cancelled: Arc::new(Cancellation::new()),
        })
    }
    pub(super) fn cancel(&self) {
        self.cancelled.cancel();
    }
    fn response(query: Query, script: Option<(Script, u8)>) -> Result<Response> {
        let reply = match query {
            Query::Reopen(_) => Reply::Reopen { script },
            Query::Rescue { .. } => Reply::Rescue {
                script: script.map(|(script, _)| script),
            },
            Query::Intent(_) => return Err("unexpected intent reply in script lookup".into()),
        };
        Ok(Response { query, reply })
    }
    pub(super) fn reply(&mut self) -> Result<Option<Response>> {
        if self.cancelled.is_cancelled() {
            return Ok(None);
        }
        let Some((query, receiver)) = &self.active else {
            return Ok(None);
        };
        match receiver.try_recv() {
            Ok(script) => {
                let query = query.clone();
                self.active = None;
                Ok(Some(Self::response(query, script)?))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err("script lookup thread stopped".into()),
        }
    }
    pub(super) fn request(
        &mut self,
        query: Query,
        wake: Option<planner_runtime::worker::Wake>,
    ) -> Result<Option<Response>> {
        if self.cancelled.is_cancelled() {
            return Ok(None);
        }
        if self.active.is_some() {
            return Err("script lookup already running".into());
        }
        let (stage, raid, owned, roster, window) = match &query {
            Query::Reopen(q) => {
                let plan = self.reopen.as_ref().ok_or("reopen not admitted")?;
                let target = plan
                    .targets
                    .get(q.index)
                    .ok_or("reopen target outside admitted scope")?;
                if q.attempt_id != self.attempt
                    || q.stage_id != target.script_stage_id
                    || q.raid != target.target.is_raid
                    || !matches!(
                        target.kind,
                        TargetKind::ReopenRaid | TargetKind::ReopenProxy
                    )
                    || !self.handled.insert(q.index)
                {
                    return Err("reopen script query differs from admitted stage".into());
                }
                (
                    q.stage_id.clone(),
                    Some(q.raid),
                    plan.reopen_operators
                        .clone()
                        .ok_or("reopen roster unavailable")?,
                    plan.operator_roster.clone(),
                    plan.available_from..plan.available_until,
                )
            }
            Query::Rescue {
                attempt_id,
                stage_id,
            } => {
                let context = self
                    .rescue
                    .take()
                    .ok_or("annihilation rescue not admitted")?;
                if attempt_id != &self.attempt || stage_id != &context.candidate.stage_id {
                    return Err("annihilation rescue differs from admitted rotation".into());
                }
                (
                    stage_id.clone(),
                    None,
                    context.owned_operators,
                    context.operator_roster,
                    context.candidate.available_from..context.candidate.available_until,
                )
            }
            Query::Intent(_) => return Err("unexpected intent in script lookup".into()),
        };
        if !window.contains(&chrono::Utc::now().timestamp()) {
            return Ok(Some(Self::response(query, None)?));
        }
        let (sender, receiver) = channel();
        let cancel = self.cancelled.clone();
        std::thread::spawn(move || {
            let eligible: &dyn planner_planning::copilot::OperatorEligibility = roster
                .as_ref()
                .map(|r| r as &dyn planner_planning::copilot::OperatorEligibility)
                .unwrap_or(&owned);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let client = planner_runtime::http::PublicClient::new().ok()?;
                let mut source = CopilotSource::new(&client, &cancel);
                match raid {
                    Some(raid) => source.reopen_script(&stage, raid, eligible).ok().flatten(),
                    None => source
                        .rescue_script(&stage, eligible)
                        .ok()
                        .flatten()
                        .map(|script| (script, 0)),
                }
            }));
            if let Ok(reply) = result {
                let _ = sender.send(reply);
            }
            drop(sender);
            if let Some(wake) = wake {
                wake();
            }
        });
        self.active = Some((query, receiver));
        Ok(None)
    }
}
impl Drop for Broker {
    fn drop(&mut self) {
        self.cancel();
    }
}
