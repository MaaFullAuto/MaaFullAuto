use super::*;
pub struct ManagedExecutor {
    worker: planner_runtime::worker::Worker,
    root: std::path::PathBuf,
    attempt: String,
    manifest: Vec<planner_planning::daily::AdmittedBusiness>,
    intent: Option<planner_planning::daily::OrundumIntent>,
    query: Option<planner_execution::intent::IntentRequest>,
    signals: Vec<crate::daily::Signal>,
    wake: Option<planner_runtime::worker::Wake>,
    outcome: Option<crate::daily::BusinessReport>,
    invalid: bool,
    preparation_evidence: String,
    scripts: Option<stage_scripts::Broker>,
    admitted: bool,
}
impl ManagedExecutor {
    pub fn spawn(
        executable: &std::path::Path,
        request: &planner_execution::request::ExecutorRequest,
        control_root: &std::path::Path,
        preparation_evidence: String,
    ) -> Result<Self> {
        request.validate()?;
        let worker = planner_runtime::worker::Worker::spawn_payload(
            executable,
            &request.spec,
            control_root,
            serde_json::to_value(request)?,
        )?;
        Ok(Self {
            worker,
            root: request.prepared.root.clone(),
            attempt: request.spec.attempt_id.clone(),
            manifest: request.prepared.admitted.plan.businesses.clone(),
            intent: request.prepared.admitted.plan.orundum.clone(),
            query: None,
            signals: Vec::new(),
            wake: None,
            outcome: None,
            invalid: false,
            preparation_evidence,
            scripts: stage_scripts::Broker::for_request(request),
            admitted: false,
        })
    }
    fn load_after_exit(&mut self, os_success: bool) -> Result<()> {
        if self.outcome.is_some() {
            return Ok(());
        }
        let protocol_ok = self
            .worker
            .report()
            .is_some_and(|report| report.attempt_id == self.attempt);
        let outcome = planner_execution::report::read_outcome(&self.root, &self.attempt)?;
        let mut report = business_report(outcome, &self.manifest, &self.preparation_evidence)?;
        if !os_success || !protocol_ok {
            report.recovery_required = true;
            for business in &mut report.tasks {
                business.retryable = false;
            }
            self.invalid = true;
        }
        self.outcome = Some(report);
        Ok(())
    }
}
impl crate::runtime::ManagedWorker for ManagedExecutor {
    fn request_yield(&mut self) -> Result<()> {
        Ok(self.worker.request_yield()?)
    }
    fn business_report(&self) -> Option<crate::daily::BusinessReport> {
        self.outcome.clone()
    }
    fn set_wake(&mut self, wake: planner_runtime::worker::Wake) {
        self.worker.set_wake(wake.clone());
        self.wake = Some(wake);
    }
    fn daily_signals(&mut self) -> Vec<crate::daily::Signal> {
        std::mem::take(&mut self.signals)
    }
    fn intent_reply(&mut self, query_id: &str, allowed: bool) -> Result<()> {
        use planner_execution::worker::{Query, Reply, Response};
        let query = self
            .query
            .as_ref()
            .filter(|query| query.query_id == query_id)
            .ok_or("production intent query identity missing")?;
        Ok(self.worker.reply(serde_json::to_value(Response {
            query: Query::Intent(query.clone()),
            reply: Reply::Intent { allowed },
        })?)?)
    }
    fn poll(&mut self) -> Result<Vec<planner_runtime::worker::Event>> {
        use planner_execution::worker::Query;
        use planner_runtime::worker::Event;
        let events = self.worker.poll()?;
        let mut script = match &mut self.scripts {
            Some(scripts) => scripts.reply()?,
            None => None,
        };
        let mut visible = Vec::new();
        for event in events {
            let Event::Query { request } = event else {
                visible.push(event);
                continue;
            };
            if !self.admitted {
                return Err("unadmitted executor query".into());
            }
            match serde_json::from_value(request)? {
                Query::Intent(query) => {
                    planner_execution::intent::validate(&query, &self.attempt)?;
                    let intent = self
                        .intent
                        .as_ref()
                        .ok_or("executor requested an unplanned production intent")?;
                    if query.intent_id != intent.intent_id
                        || query.business_id != intent.business_id
                        || self.query.is_some()
                    {
                        return Err("executor production intent identity differs".into());
                    }
                    self.signals.push(crate::daily::Signal::IntentStart {
                        query_id: query.query_id.clone(),
                        intent_id: query.intent_id.clone(),
                        business_id: query.business_id.clone(),
                    });
                    self.query = Some(query);
                }
                query @ (Query::Reopen(_) | Query::Rescue { .. }) => {
                    let broker = self
                        .scripts
                        .as_mut()
                        .ok_or("executor requested an unplanned stage script")?;
                    script = broker.request(query, self.wake.clone())?;
                }
            }
        }
        if let Some(response) = script {
            self.worker.reply(serde_json::to_value(response)?)?;
        }
        Ok(visible)
    }
    fn admit(&mut self, allowed: bool) -> Result<()> {
        self.worker.admit(allowed)?;
        self.admitted = allowed;
        Ok(())
    }
    fn cancel(&mut self) -> Result<()> {
        if let Some(scripts) = &self.scripts {
            scripts.cancel();
        }
        Ok(self.worker.cancel()?)
    }
    fn try_exit(&mut self) -> Result<Option<bool>> {
        let status = self.worker.try_exit()?;
        if let Some(status) = status {
            // Result may have landed between the actor's poll and actual process exit.
            self.worker.poll()?;
            if self.load_after_exit(status.success()).is_err() {
                self.invalid = true;
            }
            Ok(Some(status.success()))
        } else {
            Ok(None)
        }
    }
    fn report(&self) -> Option<planner_runtime::core::RunReport> {
        self.worker.report().cloned()
    }
    fn failure(&self) -> bool {
        self.invalid || self.worker.failure().is_some()
    }
    fn terminate(&mut self) -> Result<()> {
        if let Some(scripts) = &self.scripts {
            scripts.cancel();
        }
        Ok(self.worker.terminate()?)
    }
    fn close_control(&mut self) {
        if let Some(scripts) = &self.scripts {
            scripts.cancel();
        }
        self.worker.close_control();
    }
    fn request_termination(&mut self) -> Result<()> {
        Ok(self.worker.request_termination()?)
    }
}
