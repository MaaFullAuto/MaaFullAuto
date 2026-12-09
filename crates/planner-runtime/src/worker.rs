//! Parent/child control uses stdin and events use a dedicated Windows named pipe.
//! Native DLL stdout and stderr stay in the worker log.
use crate::cancellation::Cancellation;
use crate::{
    Error, Result,
    core::{CoreApi, DynamicCore, RunReport, RunSpec},
    mumu::NativeSessions,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Control {
    Owned,
    Admit { allowed: bool },
    Cancel,
    Yield,
    Reply { response: serde_json::Value },
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Identity {
        pid: u32,
        attempt_id: String,
    },
    Ready,
    Running,
    TaskChanged {
        task: Option<TaskKind>,
    },
    Startup {
        notice: crate::core::StartupNotice,
    },
    InfrastCompleted {
        business_id: String,
        completed_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room_confirmed_ms: Option<u64>,
    },
    MuMuIdentityUnavailable,
    Query {
        request: serde_json::Value,
    },
    Result {
        report: RunReport,
    },
    Failure {
        error: String,
    },
}
/// A displayable game activity. Worker progress carries no task parameters or OCR data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Startup,
    Closedown,
    Infrast,
    Processing,
    Recruit,
    Credit,
    Rewards,
    Fight,
    Annihilation,
    Copilot,
    ActivityClearance,
    ActivityReward,
    ActivityShop,
    Sss,
    Stronghold,
    Other,
}
impl TaskKind {
    pub fn from_core(name: &str) -> Self {
        match name {
            "StartUp" => Self::Startup,
            "CloseDown" => Self::Closedown,
            "Infrast" => Self::Infrast,
            "Recruit" => Self::Recruit,
            "Mall" => Self::Credit,
            "Award" => Self::Rewards,
            "Fight" => Self::Fight,
            "Clearance" => Self::ActivityClearance,
            "Copilot" => Self::Copilot,
            "SSSCopilot" => Self::Sss,
            "StrongholdProtocol" => Self::Stronghold,
            _ => Self::Other,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub attempt_id: String,
    pub created_at: String,
    pub executable: PathBuf,
}
#[cfg(windows)]
use std::process::{Command, Stdio};

const IDENTITY_FILE: &str = "process-identity.json";
/// Read only the attempt-bound identity at the admitted private controller root.
pub fn read_identity(root: &Path, attempt: &str) -> Result<ProcessIdentity> {
    crate::cache::reject_reparse(root)?;
    let path = root.join(IDENTITY_FILE);
    crate::cache::reject_reparse(&path)?;
    let mut bytes = Vec::new();
    File::open(path)?.take(16385).read_to_end(&mut bytes)?;
    if bytes.len() > 16384 {
        return Err(Error::Invalid("worker identity exceeds budget".into()));
    }
    let identity: ProcessIdentity = serde_json::from_slice(&bytes)?;
    if identity.pid == 0
        || identity.attempt_id != attempt
        || !identity.executable.is_absolute()
        || chrono::DateTime::parse_from_rfc3339(&identity.created_at).is_err()
    {
        return Err(Error::Invalid("worker process identity differs".into()));
    }
    Ok(identity)
}
#[cfg(windows)]
fn child_created_at(child: &Child) -> Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetProcessTimes};
    let mut created = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exited = created;
    let mut kernel = created;
    let mut user = created;
    if unsafe {
        GetProcessTimes(
            child.as_raw_handle().cast(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    let ticks = ((created.dwHighDateTime as u64) << 32) | created.dwLowDateTime as u64;
    let unix = ticks
        .checked_sub(116444736000000000)
        .ok_or_else(|| Error::Invalid("worker creation time invalid".into()))?;
    Ok(chrono::DateTime::from_timestamp(
        (unix / 10_000_000) as i64,
        ((unix % 10_000_000) * 100) as u32,
    )
    .ok_or_else(|| Error::Invalid("worker timestamp invalid".into()))?
    .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true))
}
#[cfg(windows)]
fn publish_identity(root: &Path, identity: &ProcessIdentity) -> Result<()> {
    crate::cache::reject_reparse(root)?;
    let bytes = serde_json::to_vec(identity)?;
    if bytes.len() > 16384 {
        return Err(Error::Invalid("worker identity exceeds budget".into()));
    }
    let mut pending = tempfile::NamedTempFile::new_in(root)?;
    pending.write_all(&bytes)?;
    pending.as_file().sync_all()?;
    pending
        .persist_noclobber(root.join(IDENTITY_FILE))
        .map_err(|error| Error::Io(error.error))?
        .sync_all()?;
    Ok(())
}
const EVENT_PIPE_PREFIX: &str = r"\\.\pipe\maa-planner-worker-";
#[cfg(windows)]
const EVENT_BUDGET: usize = 16 * 1024 * 1024;

pub fn connect_events(pipe: &OsStr) -> Result<File> {
    crate::require_windows()?;
    let valid = pipe
        .to_str()
        .and_then(|name| name.strip_prefix(EVENT_PIPE_PREFIX))
        .is_some_and(|name| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()));
    if !valid {
        return Err(Error::Invalid("invalid worker event pipe name".into()));
    }
    Ok(OpenOptions::new().write(true).open(Path::new(pipe))?)
}

pub fn send_event(pipe: &mut File, event: &Event) -> Result<()> {
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    pipe.write_all(&line)?;
    Ok(())
}

/// Called by the worker binary only. Denies execution on WSL/Linux.
pub fn worker_main(request_path: &Path, event_pipe: &OsStr) -> Result<()> {
    crate::require_windows()?;
    let spec: RunSpec = serde_json::from_slice(&fs::read(request_path)?)?;
    spec.validate()?;
    let mut protocol = connect_events(event_pipe)?;
    send_event(
        &mut protocol,
        &Event::Identity {
            pid: std::process::id(),
            attempt_id: spec.attempt_id.clone(),
        },
    )?;
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let owned = lines
        .next()
        .ok_or_else(|| Error::Runtime("controller closed before ownership".into()))??;
    if !matches!(serde_json::from_str::<Control>(&owned)?, Control::Owned) {
        return Err(Error::Invalid(
            "worker requires process ownership acknowledgment".into(),
        ));
    }
    let mut core = DynamicCore::load(&spec.library)?;
    if core.version()?.trim_start_matches('v') != spec.expected_core_version.trim_start_matches('v')
    {
        return Err(Error::Invalid("worker Core probe version mismatch".into()));
    }
    send_event(&mut protocol, &Event::Ready)?;
    let admit = lines
        .next()
        .ok_or_else(|| Error::Runtime("controller closed before admission".into()))??;
    if !matches!(
        serde_json::from_str::<Control>(&admit)?,
        Control::Admit { allowed: true }
    ) {
        return Err(Error::Cancelled);
    }
    drop(lines);
    let cancel = Arc::new(Cancellation::new());
    let reader_cancel = cancel.clone();
    std::thread::spawn(move || {
        // Cancel, malformed control, and EOF all request the same safe cooperative stop.
        let mut byte = [0; 1];
        let _ = std::io::stdin().read(&mut byte);
        reader_cancel.cancel();
    });
    send_event(&mut protocol, &Event::Running)?;
    let result =
        crate::core::execute_observed(&mut core, &spec, &NativeSessions, &cancel, &mut |task| {
            let _ = send_event(&mut protocol, &Event::TaskChanged { task });
        });
    match result {
        Ok(report) => send_event(&mut protocol, &Event::Result { report }),
        Err(error) => {
            send_event(
                &mut protocol,
                &Event::Failure {
                    error: error.to_string(),
                },
            )?;
            Err(error)
        }
    }
}
pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct Observation {
    frames: Vec<u8>,
    error: Option<Error>,
    exited: bool,
    wake: Option<Wake>,
}

struct Observations {
    state: Mutex<Observation>,
    changed: crossbeam_channel::Receiver<()>,
    #[cfg(windows)]
    signal: crossbeam_channel::Sender<()>,
}
#[cfg(windows)]
impl Default for Observations {
    fn default() -> Self {
        let (signal, changed) = crossbeam_channel::bounded(1);
        Self {
            state: Mutex::default(),
            signal,
            changed,
        }
    }
}
impl Observations {
    #[cfg(windows)]
    fn update(&self, update: impl FnOnce(&mut Observation) -> Result<()>) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        update(&mut state)?;
        let _ = self.signal.try_send(());
        let wake = state.wake.clone();
        drop(state);
        if let Some(wake) = wake {
            wake();
        }
        Ok(())
    }

    fn wait(&self, timeout: Duration, cancel: Option<&Cancellation>) {
        let state = self.state.lock().unwrap();
        if !state.frames.is_empty() || state.error.is_some() || state.exited {
            return;
        }
        // Clear a prior notification under the same lock used to publish state.
        let _ = self.changed.try_recv();
        drop(state);
        if let Some(cancel) = cancel {
            crossbeam_channel::select! {
                recv(self.changed) -> _ => {},
                recv(cancel.signal()) -> _ => {},
                default(timeout) => {},
            }
        } else {
            let _ = self.changed.recv_timeout(timeout);
        }
    }
}

#[cfg(windows)]
mod event_pipe {
    use super::*;
    use rand::RngCore;
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use tokio::{
        io::AsyncReadExt,
        net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    };
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::{
            Pipes::GetNamedPipeClientProcessId,
            Threading::{INFINITE, WaitForSingleObject},
        },
    };

    fn runtime() -> Result<&'static tokio::runtime::Runtime> {
        static RUNTIME: std::sync::OnceLock<std::io::Result<tokio::runtime::Runtime>> =
            std::sync::OnceLock::new();
        RUNTIME
            .get_or_init(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_io()
                    .build()
            })
            .as_ref()
            .map_err(|error| Error::Runtime(format!("worker IPC runtime: {error}")))
    }

    pub(super) fn create() -> Result<(NamedPipeServer, OsString)> {
        let mut id = [0; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut id)
            .map_err(|_| Error::Runtime("worker event pipe ID generation failed".into()))?;
        let name = format!("{EVENT_PIPE_PREFIX}{}", hex::encode(id));
        let _entered = runtime()?.enter();
        let pipe = ServerOptions::new()
            .access_outbound(false)
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .max_instances(1)
            .in_buffer_size(64 * 1024)
            .create(&name)?;
        Ok((pipe, name.into()))
    }

    pub(super) fn observe(
        mut pipe: NamedPipeServer,
        child: &Child,
        observations: Arc<Observations>,
    ) -> Result<tokio::task::JoinHandle<()>> {
        let pid = child.id();
        let handle = child.as_handle().try_clone_to_owned()?;
        let runtime = runtime()?;
        let mut exit = runtime.spawn_blocking(move || {
            let result = unsafe { WaitForSingleObject(handle.as_raw_handle().cast(), INFINITE) };
            match result {
                WAIT_OBJECT_0 => Ok(()),
                WAIT_TIMEOUT => Err(Error::Runtime(
                    "unexpected worker process wait timeout".into(),
                )),
                _ => Err(std::io::Error::last_os_error().into()),
            }
        });
        Ok(runtime.spawn(async move {
            let result = async {
                loop {
                    // Prefer a queued connection over an already signaled process exit.
                    tokio::select! {
                        biased;
                        connected = pipe.connect() => connected?,
                        exited = &mut exit => {
                            exited.map_err(std::io::Error::other)??;
                            return Ok(true);
                        }
                    }
                    let mut actual = 0;
                    if unsafe {
                        GetNamedPipeClientProcessId(pipe.as_raw_handle().cast(), &mut actual)
                    } == 0
                    {
                        return Err(std::io::Error::last_os_error().into());
                    }
                    if actual == pid {
                        break;
                    }
                    pipe.disconnect()?;
                }
                let mut partial = Vec::new();
                let mut buffer = [0; 8192];
                loop {
                    let count = pipe.read(&mut buffer).await?;
                    if count == 0 {
                        break;
                    }
                    partial.extend_from_slice(&buffer[..count]);
                    if partial.len() > EVENT_BUDGET {
                        return Err(Error::Invalid("worker event frame exceeds budget".into()));
                    }
                    if let Some(last) = partial.iter().rposition(|byte| *byte == b'\n') {
                        observations.update(|state| {
                            if state.frames.len() + last + 1 > EVENT_BUDGET {
                                return Err(Error::Invalid(
                                    "worker event queue exceeds budget".into(),
                                ));
                            }
                            state.frames.extend(partial.drain(..=last));
                            Ok(())
                        })?;
                    }
                }
                if !partial.is_empty() {
                    return Err(Error::Invalid(
                        "worker event pipe closed inside a frame".into(),
                    ));
                }
                Ok(false)
            }
            .await;
            let already_exited = matches!(result, Ok(true));
            if let Err(error) = result {
                let _ = observations.update(|state| {
                    state.error = Some(error);
                    Ok(())
                });
            }
            drop(pipe);
            let exit_result = if already_exited {
                Ok(())
            } else {
                exit.await
                    .map_err(std::io::Error::other)
                    .map_err(Error::Io)
                    .and_then(|value| value)
            };
            let _ = observations.update(|state| {
                match exit_result {
                    Ok(()) => state.exited = true,
                    Err(error) => state.error = Some(error),
                }
                Ok(())
            });
        }))
    }
}

pub struct Worker {
    child: Child,
    input: Option<ChildStdin>,
    events: Arc<Observations>,
    #[cfg(windows)]
    event_task: tokio::task::JoinHandle<()>,
    attempt_id: String,
    owned: bool,
    ready: bool,
    admitted: bool,
    finished: bool,
    report: Option<RunReport>,
    failure: Option<String>,
    callbacks: PathBuf,
    #[cfg(windows)]
    _job: crate::process::ProcessJob,
}
impl Worker {
    /// Caller must establish private ACLs on root and retain snapshot pins/instance occupancy until actual exit.
    pub fn spawn(executable: &Path, spec: &RunSpec, root: &Path) -> Result<Self> {
        Self::spawn_payload(executable, spec, root, serde_json::to_value(spec)?)
    }
    /// Launch a protocol-compatible worker with an extended request envelope. Identity,
    /// callbacks and process ownership always use the independently validated RunSpec.
    #[cfg(windows)]
    pub fn spawn_payload(
        executable: &Path,
        spec: &RunSpec,
        root: &Path,
        payload: serde_json::Value,
    ) -> Result<Self> {
        crate::require_windows()?;
        spec.validate()?;
        if !executable.is_absolute() {
            return Err(Error::Invalid("absolute worker executable required".into()));
        }
        let executable_identity = std::fs::canonicalize(executable)?;
        fs::create_dir(root)?;
        let request = root.join("request.json");
        fs::write(&request, serde_json::to_vec(&payload)?)?;
        let (pipe, event_pipe) = event_pipe::create()?;
        let log = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(root.join("worker.log"))?;
        let mut command = Command::new(executable);
        command
            .arg("--request")
            .arg(request)
            .arg("--event-pipe")
            .arg(event_pipe)
            .stdin(Stdio::piped())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.spawn()?;
        #[cfg(windows)]
        let job = match crate::process::ProcessJob::assign(&child) {
            Ok(job) => job,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        // No Owned ACK can be sent until the durable PID+birth record exists.
        let identity = (|| -> Result<_> {
            Ok(ProcessIdentity {
                pid: child.id(),
                attempt_id: spec.attempt_id.clone(),
                created_at: child_created_at(&child)?,
                executable: executable_identity,
            })
        })();
        let identity = identity.and_then(|identity| publish_identity(root, &identity));
        if let Err(error) = identity {
            child.stdin.take();
            let _ = child.kill();
            child.wait()?;
            return Err(error);
        }
        let input = child.stdin.take();
        let events = Arc::new(Observations::default());
        let event_task = match event_pipe::observe(pipe, &child, events.clone()) {
            Ok(task) => task,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        Ok(Self {
            child,
            input,
            events,
            event_task,
            attempt_id: spec.attempt_id.clone(),
            owned: false,
            ready: false,
            admitted: false,
            finished: false,
            report: None,
            failure: None,
            callbacks: spec.callbacks.clone(),
            #[cfg(windows)]
            _job: job,
        })
    }
    #[cfg(not(windows))]
    pub fn spawn_payload(
        _executable: &Path,
        _spec: &RunSpec,
        _root: &Path,
        _payload: serde_json::Value,
    ) -> Result<Self> {
        Err(Error::Runtime("native Windows required".into()))
    }

    pub fn set_wake(&mut self, wake: Wake) {
        let mut state = self.events.state.lock().unwrap();
        let pending = !state.frames.is_empty() || state.error.is_some() || state.exited;
        state.wake = Some(wake.clone());
        drop(state);
        if pending {
            wake();
        }
    }

    pub fn wait_for_activity(&self, timeout: Duration) {
        self.events.wait(timeout, None);
    }

    pub fn wait_for_activity_or_cancel(&self, timeout: Duration, cancel: &Cancellation) {
        self.events.wait(timeout, Some(cancel));
    }

    #[cfg(windows)]
    pub fn wait_for_process_exit(&self, timeout: Duration) -> Result<bool> {
        use std::os::windows::io::AsRawHandle;
        Ok(crate::process::wait_handles(&[self.child.as_raw_handle()], Some(timeout))?.is_some())
    }

    #[cfg(not(windows))]
    pub fn wait_for_process_exit(&self, _timeout: Duration) -> Result<bool> {
        Err(Error::Runtime("native Windows required".into()))
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }
    pub fn report(&self) -> Option<&RunReport> {
        self.report.as_ref()
    }
    /// Closing the parent control pipe requests cooperative Core stop, leaving MuMu running.
    pub fn close_control(&mut self) {
        self.input.take();
    }
    fn control(&mut self, value: &Control) -> Result<()> {
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| Error::Runtime("worker control closed".into()))?;
        let mut line = serde_json::to_vec(value)?;
        line.push(b'\n');
        input.write_all(&line)?;
        input.flush()?;
        Ok(())
    }
    /// Tailing complete events does not admit game actions. Caller explicitly acknowledges Ready.
    pub fn poll(&mut self) -> Result<Vec<Event>> {
        let (lines, error) = {
            let mut state = self.events.state.lock().unwrap();
            (std::mem::take(&mut state.frames), state.error.take())
        };
        if let Some(error) = error {
            return Err(error);
        }
        let mut events = Vec::new();
        for line in lines.split(|b| *b == b'\n').filter(|v| !v.is_empty()) {
            let event: Event = serde_json::from_slice(line)?;
            match &event {
                Event::Identity { pid, attempt_id } => {
                    if self.owned || *pid != self.child.id() || attempt_id != &self.attempt_id {
                        return Err(Error::Invalid("worker process identity mismatch".into()));
                    }
                    self.control(&Control::Owned)?;
                    self.owned = true;
                }
                Event::Ready if self.owned && !self.admitted && !self.ready => {
                    self.ready = true;
                }
                Event::Result { report }
                    if self.admitted
                        && !self.finished
                        && report.attempt_id == self.attempt_id
                        && report.callbacks == self.callbacks =>
                {
                    self.finished = true;
                    self.report = Some(report.clone());
                }
                Event::Failure { error } if self.owned && !self.finished => {
                    self.finished = true;
                    self.failure = Some(error.clone());
                }
                Event::Running if self.admitted => {}
                Event::TaskChanged { .. }
                | Event::Startup { .. }
                | Event::InfrastCompleted { .. }
                | Event::MuMuIdentityUnavailable
                | Event::Query { .. }
                    if self.admitted && !self.finished => {}
                _ => return Err(Error::Invalid("out-of-order worker event".into())),
            }
            events.push(event);
        }
        Ok(events)
    }
    pub fn admit(&mut self, allowed: bool) -> Result<()> {
        if !self.ready || self.admitted {
            return Err(Error::Invalid("worker not waiting for admission".into()));
        }
        self.control(&Control::Admit { allowed })?;
        self.admitted = true;
        Ok(())
    }
    pub fn reply(&mut self, response: serde_json::Value) -> Result<()> {
        self.control(&Control::Reply { response })
    }

    pub fn request_yield(&mut self) -> Result<()> {
        self.control(&Control::Yield)
    }

    pub fn cancel(&mut self) -> Result<()> {
        self.control(&Control::Cancel)
    }
    pub fn wait(&mut self, timeout: Duration) -> Result<()> {
        let start = Instant::now();
        loop {
            self.poll()?;
            if let Some(status) = self.try_exit()? {
                if !status.success() || !self.finished || self.failure.is_some() {
                    return Err(Error::Runtime(format!(
                        "worker exit is uncertain ({status}); recovery evidence required"
                    )));
                }
                return Ok(());
            }
            if start.elapsed() > timeout {
                return Err(Error::Runtime(
                    "worker has not exited; retain resource ownership".into(),
                ));
            }
            self.wait_for_activity(timeout.saturating_sub(start.elapsed()));
        }
    }
    /// Force exit is a recovery condition, never proof the game operation was cancelled.
    pub fn terminate(&mut self) -> Result<()> {
        self.request_termination()?;
        self.child.wait()?;
        Err(Error::Runtime(
            "worker forcibly terminated; operation requires recovery".into(),
        ))
    }
    /// Request termination without waiting. The caller still owns the process and its resources.
    pub fn request_termination(&mut self) -> Result<()> {
        self.close_control();
        Ok(self.child.kill()?)
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.input.take();
        #[cfg(windows)]
        self.event_task.abort();
    }
}
pub fn arguments() -> Result<Option<(PathBuf, OsString)>> {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else {
        return Err(Error::Invalid(
            "expected --probe or --request/--event-pipe".into(),
        ));
    };
    if first == "--probe" {
        let library = PathBuf::from(
            args.next()
                .ok_or_else(|| Error::Invalid("missing probe library".into()))?,
        );
        if args.next().is_some() {
            return Err(Error::Invalid("unexpected arguments".into()));
        }
        let core = DynamicCore::load(&library)?;
        println!("{}", serde_json::json!({"core_version":core.version()?}));
        return Ok(None);
    }
    Ok(Some(parse_launch_arguments(
        std::iter::once(first).chain(args),
    )?))
}
pub fn parse_launch_arguments(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<(PathBuf, OsString)> {
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--request")) {
        return Err(Error::Invalid("expected --request".into()));
    }
    let request = PathBuf::from(
        args.next()
            .ok_or_else(|| Error::Invalid("missing request".into()))?,
    );
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--event-pipe")) {
        return Err(Error::Invalid("expected --event-pipe".into()));
    }
    let event_pipe = args
        .next()
        .ok_or_else(|| Error::Invalid("missing worker event pipe".into()))?;
    if args.next().is_some() {
        return Err(Error::Invalid("unexpected arguments".into()));
    }
    Ok((request, event_pipe))
}
impl Worker {
    /// Nonblocking exit observation. Resource ownership stays with the caller until this is Some.
    pub fn try_exit(&mut self) -> Result<Option<std::process::ExitStatus>> {
        if !self.events.state.lock().unwrap().exited {
            return Ok(None);
        }
        let status = Some(self.child.wait()?);
        if status.is_some()
            && let Err(error) = self.poll()
        {
            self.failure = Some(error.to_string());
        }
        Ok(status)
    }
    pub fn failure(&self) -> Option<&str> {
        self.failure.as_deref()
    }
}
