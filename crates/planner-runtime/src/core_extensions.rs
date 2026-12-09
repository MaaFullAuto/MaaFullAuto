//! One prepared handle and connection for a whole dynamic business round.
use super::*;
use crate::cancellation::Cancellation;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupNotice {
    Stalled,
    Cleared,
    TimedOut,
}

struct StartupWatch {
    started: Instant,
    advanced: Instant,
    milestone: u8,
    warning_active: bool,
}
impl StartupWatch {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            advanced: now,
            milestone: 0,
            warning_active: false,
        }
    }
    fn next_notice(&self) -> Instant {
        let deadline = self.started + Duration::from_secs(300);
        if self.warning_active {
            deadline
        } else {
            deadline.min(self.advanced + Duration::from_secs(90))
        }
    }

    fn poll(&mut self, now: Instant, milestone: u8) -> Option<StartupNotice> {
        if now.duration_since(self.started) >= Duration::from_secs(300) {
            self.warning_active = false;
            return Some(StartupNotice::TimedOut);
        }
        if milestone > self.milestone {
            self.milestone = milestone;
            self.advanced = now;
            if std::mem::take(&mut self.warning_active) {
                return Some(StartupNotice::Cleared);
            }
        } else if !self.warning_active
            && now.duration_since(self.advanced) >= Duration::from_secs(90)
        {
            self.warning_active = true;
            return Some(StartupNotice::Stalled);
        }
        None
    }
}

pub struct DynamicSession<'a> {
    api: &'a mut dyn CoreApi,
    spec: &'a RunSpec,
    cancel: &'a Cancellation,
    sink: Arc<CallbackSink>,
    deadline: Instant,
    task_ids: Vec<i32>,
    closed: bool,
    shop_yielded: bool,
}
impl<'a> DynamicSession<'a> {
    pub fn connect(
        api: &'a mut dyn CoreApi,
        spec: &'a RunSpec,
        sessions: &dyn SessionProbe,
        cancel: &'a Cancellation,
    ) -> Result<Self> {
        spec.validate()?;
        if api.version()?.trim_start_matches('v')
            != spec.expected_core_version.trim_start_matches('v')
        {
            return Err(Error::Invalid(
                "Core version differs from admitted snapshot".into(),
            ));
        }
        let sink = Arc::new(CallbackSink::create(&spec.callbacks)?);
        let deadline = Instant::now()
            .checked_add(Duration::from_secs(spec.execution_timeout_seconds))
            .ok_or_else(|| Error::Invalid("execution deadline out of range".into()))?;
        let session = Self {
            api,
            spec,
            cancel,
            sink,
            deadline,
            task_ids: vec![],
            closed: false,
            shop_yielded: false,
        };
        session.api.prepare(spec, session.sink.clone())?;
        session.check()?;
        spec.transport.verify_session(sessions)?;
        session.api.connect(spec)?;
        if spec.transport.requires_enhanced_screenshot() {
            let gate = Instant::now() + Duration::from_secs(5);
            while !session.sink.enhanced.load(Ordering::Acquire) {
                session.check()?;
                if Instant::now() >= gate {
                    return Err(Error::Runtime("enhanced screenshot not confirmed".into()));
                }
                session.sink.wait_update(cancel, gate.min(deadline));
            }
        }
        Ok(session)
    }
    pub fn check(&self) -> Result<()> {
        self.sink.check()?;
        if self.closed {
            return Err(Error::Invalid("dynamic session closed".into()));
        }
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= self.deadline {
            return Err(Error::Runtime("dynamic session timed out".into()));
        }
        if self.sink.disconnected.load(Ordering::Acquire) {
            return Err(Error::Runtime("Core connection lost".into()));
        }
        Ok(())
    }
    pub fn receive<T>(
        &self,
        replies: &crossbeam_channel::Receiver<T>,
        timeout: Duration,
    ) -> Result<T> {
        let deadline = self.deadline.min(Instant::now() + timeout);
        loop {
            self.check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(Error::Runtime("executor reply timed out".into()));
            }
            crossbeam_channel::select_biased! {
                recv(self.cancel.signal()) -> _ => return Err(Error::Cancelled),
                recv(replies) -> reply => {
                    self.check()?;
                    return reply.map_err(|_| Error::Runtime("executor control closed".into()));
                },
                recv(self.sink.callbacks) -> _ => {},
                default(remaining) => {},
            }
        }
    }

    pub fn delay(&self, duration: Duration) -> Result<()> {
        let until = Instant::now() + duration;
        loop {
            self.check()?;
            if Instant::now() >= until {
                return Ok(());
            }
            self.sink.wait_update(self.cancel, until.min(self.deadline));
        }
    }
    /// ID remains in task_ids even if start/wait subsequently fails.
    pub fn run_task(&mut self, task: &Task) -> Result<i32> {
        self.run_task_observed(task, &mut |_| {})
    }
    pub fn run_task_observed(
        &mut self,
        task: &Task,
        notice: &mut dyn FnMut(StartupNotice),
    ) -> Result<i32> {
        self.run_task_with_final_params(task, &[], notice)
    }
    /// Apply executor-owned limits after the configuration overlay.
    pub fn run_task_with_final_params(
        &mut self,
        task: &Task,
        final_params: &[(&str, serde_json::Value)],
        notice: &mut dyn FnMut(StartupNotice),
    ) -> Result<i32> {
        let mut watch = None;
        let result = (|| {
            self.check()?;
            let mut task = self.spec.configured_task(task)?;
            if !final_params.is_empty() {
                task.to_mut()
                    .params
                    .as_object_mut()
                    .ok_or_else(|| Error::Invalid("final Core params require an object".into()))?
                    .extend(
                        final_params
                            .iter()
                            .map(|(key, value)| ((*key).into(), value.clone())),
                    );
            }
            if let Some(reason) = self.spec.core_capabilities().missing_patch(&task) {
                return Err(Error::Invalid(reason.into()));
            }
            let id = self.api.append(&task)?;
            self.task_ids.push(id);
            self.sink.arm_task(id, &task.name)?;
            self.shop_yielded = false;
            let purchasing = task.name == "Custom"
                && task.params["task_names"]
                    .as_array()
                    .is_some_and(|v| v.len() == 1 && v[0] == "SS@Store@Begin");
            self.sink
                .shop_task
                .store(if purchasing { id } else { 0 }, Ordering::Release);
            if purchasing {
                *self
                    .sink
                    .shop_checkpoint
                    .lock()
                    .map_err(|_| Error::Runtime("shop checkpoint lock poisoned".into()))? = None;
            }
            self.check()?;
            if task.name == "StartUp" {
                self.sink.startup_progress.store(0, Ordering::Release);
                watch = Some(StartupWatch::new(Instant::now()));
            }
            self.api.start()?;
            let key = (id, task.name.clone());
            let mut stopped_deadline = None;
            loop {
                self.check()?;
                if let Some(watch) = &mut watch
                    && let Some(signal) = watch.poll(
                        Instant::now(),
                        self.sink.startup_progress.load(Ordering::Acquire),
                    )
                {
                    notice(signal);
                    if signal == StartupNotice::TimedOut {
                        return Err(Error::Runtime(
                            "StartUp timed out without reaching the home screen".into(),
                        ));
                    }
                }
                if purchasing && self.sink.shop_may_yield(self.cancel)? {
                    self.api.stop()?;
                    self.shop_yielded = true;
                    break;
                }
                let Some(next) = self.sink.task_pending(
                    self.api.running()?,
                    &key,
                    self.deadline,
                    &mut stopped_deadline,
                )?
                else {
                    break;
                };
                self.sink.wait_update(
                    self.cancel,
                    watch
                        .as_ref()
                        .map_or(next, |watch| next.min(watch.next_notice())),
                );
            }
            self.sink.sync()?;
            Ok(id)
        })();
        if watch.is_some_and(|watch| watch.warning_active) {
            notice(StartupNotice::Cleared);
        }
        if result.is_err() {
            // Quiesce immediately; callers may inspect evidence while retaining this object.
            let stopped = self.api.stop();
            self.closed = true;
            self.sink.sync()?;
            stopped?;
        }
        result
    }

    pub fn shop_yielded(&self) -> bool {
        self.shop_yielded
    }
    pub fn task_ids(&self) -> &[i32] {
        &self.task_ids
    }
    pub fn accepts_task(&mut self, task: &Task) -> Result<bool> {
        self.check()?;
        let task = self.spec.configured_task(task)?;
        let accepted = self.api.accepts_task(&task)?;
        self.check()?;
        Ok(accepted)
    }
    pub fn sync_callbacks(&self) -> Result<()> {
        self.sink.sync()
    }
    pub fn load_resource(&mut self, root: &Path) -> Result<()> {
        self.check()?;
        if self.api.running()? {
            return Err(Error::Invalid("resource load while running".into()));
        }
        self.api.load_resource(root)
    }
    pub fn image_png(&self, limit: usize) -> Result<Vec<u8>> {
        self.check()?;
        self.api.image_png(limit)
    }
    pub fn finish(mut self, outcome: TransportOutcome) -> Result<RunReport> {
        self.closed = true;
        self.api.stop()?;
        self.sink.sync()?;
        Ok(RunReport {
            attempt_id: self.spec.attempt_id.clone(),
            outcome,
            task_ids: self.task_ids.clone(),
            callbacks: self.spec.callbacks.clone(),
            callback_count: self.sink.count.load(Ordering::Acquire),
            enhanced_screenshot: self.sink.enhanced.load(Ordering::Acquire),
        })
    }
}
impl Drop for DynamicSession<'_> {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.api.stop();
            let _ = self.sink.sync();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shop_yield_needs_a_purchase_receipt_after_the_request_for_the_active_task() {
        let dir = tempfile::tempdir().unwrap();
        let sink = CallbackSink::create(&dir.path().join("events")).unwrap();
        let cancel = Cancellation::new();
        sink.shop_task.store(4, Ordering::Release);
        let emit = |id, node| {
            sink.consume(20002,&serde_json::to_vec(&serde_json::json!({"taskid":id,"taskchain":"Custom","subtask":"ProcessTask","details":{"task":node}})).unwrap()).unwrap()
        };
        emit(4, "SS@Store@PurchasedConfirm");
        cancel.request_yield();
        assert!(!sink.shop_may_yield(&cancel).unwrap());
        emit(5, "SS@Store@PurchasedConfirm");
        emit(4, "SS@Store@PurchaseSelected");
        assert!(!sink.shop_may_yield(&cancel).unwrap());
        emit(4, "SS@Store@RecruitSkipped");
        assert!(sink.shop_may_yield(&cancel).unwrap());
        assert!(!cancel.is_cancelled());
    }
    #[test]
    fn startup_stage_and_full_process_name_report_progress() {
        use serde_json::json;
        for stage in [
            "start_game",
            "account_switch",
            "login_navigation",
            "restart_game",
        ] {
            let payload =
                json!({"taskchain":"StartUp", "what":"StartUpStage", "details":{"stage":stage}});
            assert!(startup_milestone(20003, &payload) > 0);
            assert_eq!(startup_milestone(20002, &payload), 0);
        }
        let payload = json!({
            "taskchain":"StartUp", "subtask":"ProcessTask",
            "details":{"task":"unknown","full_task":"StartUp@Home"}
        });
        assert_eq!(startup_milestone(20002, &payload), 6);
    }

    #[test]
    fn repeated_wake_callbacks_do_not_extend_startup_budgets() {
        let t = Instant::now();
        let mut watch = StartupWatch::new(t);
        let milestone = |node: &str| {
            startup_milestone(
                20002,
                &serde_json::json!({
                    "taskchain": "StartUp", "subtask": "ProcessTask", "details": {"task": node}
                }),
            )
        };
        let wake = milestone("StartUp@StartToWakeUpOCR");
        let home = milestone("StartAtHome");
        assert_eq!(watch.poll(t, wake), None);
        assert_eq!(watch.poll(t + Duration::from_secs(89), wake), None);
        assert_eq!(
            watch.poll(t + Duration::from_secs(90), wake),
            Some(StartupNotice::Stalled)
        );
        assert_eq!(watch.poll(t + Duration::from_secs(110), wake), None);
        assert_eq!(
            watch.poll(t + Duration::from_secs(120), home),
            Some(StartupNotice::Cleared)
        );
        assert_eq!(watch.poll(t + Duration::from_secs(209), wake), None);
        assert_eq!(
            watch.poll(t + Duration::from_secs(210), wake),
            Some(StartupNotice::Stalled)
        );
        assert_eq!(
            watch.poll(t + Duration::from_secs(300), home),
            Some(StartupNotice::TimedOut)
        );
    }
}
