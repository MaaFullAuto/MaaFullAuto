//! Same-session stage execution shared by business controllers.
use crate::{
    Result,
    evidence::{Reducer, Registration, TaskGoal, TaskObservation, read_log},
    invalid,
    resources::MaterializedPlan,
};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::core::{
    CoreApi, CoreCapabilities, DynamicSession, RunReport, RunSpec, StartupNotice, Task,
    TransportOutcome,
};
use planner_runtime::mumu::SessionProbe;

pub struct Driver<'a> {
    session: DynamicSession<'a>,
    spec: &'a RunSpec,
    cancel: &'a Cancellation,
    registrations: Vec<Registration>,
    pub reducer: Reducer,
    prepared: &'a MaterializedPlan,
    phases: Vec<crate::resources::PhaseResource>,
    ask: Option<&'a crate::worker::Ask<'a>>,
}
impl<'a> Driver<'a> {
    pub fn connect(
        api: &'a mut dyn CoreApi,
        spec: &'a RunSpec,
        prepared: &'a MaterializedPlan,
        sessions: &'a dyn SessionProbe,
        cancel: &'a Cancellation,
    ) -> Result<Self> {
        prepared.verify_files()?;
        Ok(Self {
            session: DynamicSession::connect(api, spec, sessions, cancel)?,
            spec,
            cancel,
            registrations: vec![],
            reducer: Reducer::new(spec.core_capabilities()),
            prepared,
            phases: vec![],
            ask: None,
        })
    }
    pub fn core_capabilities(&self) -> CoreCapabilities {
        self.spec.core_capabilities()
    }
    pub(crate) fn missing_core_patch(&self, task: &Task) -> Result<Option<&'static str>> {
        Ok(self.spec.missing_core_patch(task)?)
    }
    pub fn shop_yielded(&self) -> bool {
        self.session.shop_yielded()
    }
    pub fn should_yield(&self) -> bool {
        self.cancel.should_yield()
    }
    pub fn check(&self) -> Result<()> {
        self.session.check()?;
        Ok(())
    }
    pub(crate) fn accepts_task(&mut self, task: &Task) -> Result<bool> {
        self.prepared.verify_files()?;
        Ok(self.session.accepts_task(task)?)
    }
    pub(crate) fn delay(&self, duration: std::time::Duration) -> Result<()> {
        Ok(self.session.delay(duration)?)
    }

    pub fn set_controller(&mut self, ask: &'a crate::worker::Ask<'a>) {
        self.ask = Some(ask);
    }

    pub(crate) fn ask(
        &self,
        query: crate::worker::Query,
        timeout: std::time::Duration,
    ) -> Result<crate::worker::Reply> {
        self.check()?;
        let ask = self
            .ask
            .ok_or_else(|| invalid("executor controller unavailable"))?;
        let result = ask(query, timeout, &self.session);
        self.check()?;
        result
    }

    pub(crate) fn reopen_script(
        &self,
        index: usize,
        stage_id: &str,
        raid: bool,
    ) -> Result<Option<(planner_planning::copilot::Script, u8)>> {
        let reply = self.ask(
            crate::worker::Query::Reopen(crate::reopen_search::Query {
                attempt_id: self.spec.attempt_id.clone(),
                index,
                stage_id: stage_id.into(),
                raid,
            }),
            std::time::Duration::from_secs(185),
        )?;
        match reply {
            crate::worker::Reply::Reopen { script } => Ok(script),
            _ => Err(invalid("missing reopen script reply")),
        }
    }
    pub(crate) fn rescue_script(
        &self,
        stage_id: &str,
    ) -> Result<Option<planner_planning::copilot::Script>> {
        let reply = self.ask(
            crate::worker::Query::Rescue {
                attempt_id: self.spec.attempt_id.clone(),
                stage_id: stage_id.into(),
            },
            std::time::Duration::from_secs(185),
        )?;
        match reply {
            crate::worker::Reply::Rescue { script } => Ok(script),
            _ => Err(invalid("missing annihilation rescue reply")),
        }
    }
    pub fn now(&self) -> Result<i64> {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid("clock before epoch"))?
            .as_secs()
            .try_into()
            .map_err(|_| invalid("clock overflow"))
    }
    pub fn perform(
        &mut self,
        task: Task,
        business: &str,
        goal: TaskGoal,
    ) -> Result<TaskObservation> {
        self.perform_observed(task, business, goal, &mut |_| {})
    }
    pub(crate) fn perform_observed(
        &mut self,
        task: Task,
        business: &str,
        goal: TaskGoal,
        notice: &mut dyn FnMut(StartupNotice),
    ) -> Result<TaskObservation> {
        self.perform_with_final_params(task, business, goal, &[], notice)
    }
    pub(crate) fn perform_with_final_params(
        &mut self,
        task: Task,
        business: &str,
        goal: TaskGoal,
        final_params: &[(&str, serde_json::Value)],
        notice: &mut dyn FnMut(StartupNotice),
    ) -> Result<TaskObservation> {
        let mut validation = Reducer::default();
        validation.register(Registration {
            task_id: 1,
            business_id: business.into(),
            core_type: task.name.clone(),
            goal: goal.clone(),
        })?;
        if self.registrations.len() >= 10000 {
            return Err(invalid("dynamic stage budget"));
        }
        self.prepared.verify_files()?;
        for phase in &self.phases {
            phase.verify()?;
        }
        let before = self.session.task_ids().len();
        let result = self
            .session
            .run_task_with_final_params(&task, final_params, notice);
        let id = self.session.task_ids().get(before).copied();
        if let Some(task_id) = id {
            self.registrations.push(Registration {
                task_id,
                business_id: business.into(),
                core_type: task.name,
                goal,
            });
        }
        // Rebuild deterministically from the durable journal, including callbacks preceding API errors.
        // This keeps positive facts idempotent and bounded by read_log's hard budgets.
        self.session.sync_callbacks()?;
        let mut reducer = Reducer::new(self.core_capabilities());
        for registration in &self.registrations {
            reducer.register(registration.clone())?;
        }
        let read = read_log(&self.spec.callbacks, &mut reducer)?;
        self.reducer = reducer;
        if read.partial_tail || read.invalid_line.is_some() {
            return Err(invalid("dynamic callback journal incomplete"));
        }
        result?;
        self.prepared.verify_files()?;
        for phase in &self.phases {
            phase.verify()?;
        }
        self.reducer
            .task(id.ok_or_else(|| invalid("append produced no identity"))?)
            .cloned()
            .ok_or_else(|| invalid("stage observation missing"))
    }
    pub fn step(&mut self, prefix: &str, name: &str, business: &str) -> Result<TaskObservation> {
        self.perform(
            Task::custom(&format!("{prefix}@{name}")),
            business,
            TaskGoal::Nodes {
                all: vec![name.into()],
                any: vec![],
            },
        )
    }
    pub(crate) fn has_node_definition(&self, prefix: &str, node: &str) -> bool {
        self.prepared
            .admitted
            .plan
            .resource_tasks
            .contains_key(&format!("{prefix}@{node}"))
    }
    pub fn install_phase(
        &mut self,
        name: &str,
        nodes: &std::collections::BTreeMap<String, serde_json::Value>,
        attachments: &std::collections::BTreeMap<String, planner_planning::daily::Attachment>,
    ) -> Result<std::collections::BTreeMap<String, std::path::PathBuf>> {
        self.check()?;
        let phase =
            crate::resources::materialize_phase(&self.prepared.root, name, nodes, attachments)?;
        phase.verify()?;
        self.session.load_resource(&phase.root)?;
        let files = phase.files.clone();
        self.phases.push(phase);
        Ok(files)
    }
    pub fn observation_directory(&self, name: &str) -> Result<std::path::PathBuf> {
        crate::resources::private_directory(&self.prepared.root, name)
    }
    pub fn image_png(&self) -> Result<Vec<u8>> {
        let bytes = self.session.image_png(crate::png::MAX_BYTES)?;
        crate::png::decode(&bytes)?;
        Ok(bytes)
    }
    pub fn finish(self, outcome: TransportOutcome) -> Result<(RunReport, Reducer)> {
        let report = self.session.finish(outcome)?;
        let mut reducer = Reducer::new(self.spec.core_capabilities());
        for registration in self.registrations {
            reducer.register(registration)?;
        }
        match read_log(&self.spec.callbacks, &mut reducer) {
            Ok(read) => {
                reducer.journal_incomplete = read.partial_tail
                    || read.invalid_line.is_some()
                    || read.events != report.callback_count;
            }
            Err(_) => {
                reducer = self.reducer;
                reducer.journal_incomplete = true;
            }
        }
        Ok((report, reducer))
    }
}
pub fn completed(observation: &TaskObservation) -> bool {
    observation.started && observation.chain == crate::evidence::ChainStatus::Completed
}
pub fn has_node(observation: &TaskObservation, node: &str) -> bool {
    observation
        .nodes
        .iter()
        .any(|n| n.node.rsplit('@').next() == Some(node))
}
