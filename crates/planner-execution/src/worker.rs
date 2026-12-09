//! Execution-owned disposable worker; the parent retains runtime's JobObject controller.
use crate::{Result, invalid, request::ExecutorRequest};
use planner_runtime::cancellation::Cancellation;
use planner_runtime::{
    core::{CoreApi, DynamicCore, DynamicSession},
    mumu::NativeSessions,
    worker::{Control, Event, connect_events, send_event},
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    ffi::OsStr,
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
    sync::Arc,
    time::Duration,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Query {
    Intent(crate::intent::IntentRequest),
    Reopen(crate::reopen_search::Query),
    Rescue {
        attempt_id: String,
        stage_id: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Rescue {
        script: Option<planner_planning::copilot::Script>,
    },
    Intent {
        allowed: bool,
    },
    Reopen {
        script: Option<(planner_planning::copilot::Script, u8)>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Response {
    pub query: Query,
    pub reply: Reply,
}

pub type Ask<'a> = dyn Fn(Query, Duration, &DynamicSession<'_>) -> Result<Reply> + 'a;

fn control(reader: &mut impl BufRead) -> Result<Control> {
    const LIMIT: u64 = 16 * 1024 * 1024;
    let mut bytes = vec![];
    reader.take(LIMIT + 1).read_until(b'\n', &mut bytes)?;
    if bytes.len() as u64 > LIMIT || !bytes.ends_with(b"\n") {
        return Err(invalid("missing or oversized worker control"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}
enum WorkerPayload {
    Daily(Box<ExecutorRequest>),
    Raw(Box<planner_runtime::core::RunSpec>),
}

impl WorkerPayload {
    fn parse(bytes: &[u8]) -> Result<Self> {
        match serde_json::from_slice::<ExecutorRequest>(bytes) {
            Ok(request) => Ok(Self::Daily(Box::new(request))),
            Err(daily_error) => {
                match serde_json::from_slice::<planner_runtime::core::RunSpec>(bytes) {
                    Ok(spec) => Ok(Self::Raw(Box::new(spec))),
                    Err(_) => Err(daily_error.into()),
                }
            }
        }
    }

    fn spec(&self) -> &planner_runtime::core::RunSpec {
        match self {
            Self::Daily(request) => &request.spec,
            Self::Raw(spec) => spec,
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Daily(request) => request.validate(),
            Self::Raw(spec) => Ok(spec.validate()?),
        }
    }
}

pub fn worker_main(request_path: &Path, event_pipe: &OsStr) -> Result<()> {
    planner_runtime::require_windows()?;
    planner_runtime::cache::reject_reparse(request_path)?;
    let mut bytes = vec![];
    fs::File::open(request_path)?
        .take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err(invalid("executor request byte budget"));
    }
    let payload = WorkerPayload::parse(&bytes)?;
    payload.validate()?;
    let mut protocol = connect_events(event_pipe)?;
    send_event(
        &mut protocol,
        &Event::Identity {
            pid: std::process::id(),
            attempt_id: payload.spec().attempt_id.clone(),
        },
    )?;
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin);
    if !matches!(control(&mut reader)?, Control::Owned) {
        return Err(invalid("executor requires ownership acknowledgment"));
    }
    let mut api = DynamicCore::load(&payload.spec().library)?;
    if api.version()?.trim_start_matches('v')
        != payload.spec().expected_core_version.trim_start_matches('v')
    {
        return Err(invalid("executor Core version mismatch"));
    }
    payload.validate()?;
    send_event(&mut protocol, &Event::Ready)?;
    if !matches!(control(&mut reader)?, Control::Admit { allowed: true }) {
        return Err(invalid("executor not admitted"));
    }
    let cancel = Arc::new(Cancellation::new());
    let reader_cancel = cancel.clone();
    let (responses, replies) = crossbeam_channel::bounded(1);
    std::thread::spawn(move || {
        while let Ok(command) = control(&mut reader) {
            match command {
                Control::Yield => reader_cancel.request_yield(),
                Control::Reply { response } => {
                    if responses.try_send(response).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        // Cancel, invalid control and EOF all stop the current execution.
        reader_cancel.cancel();
    });
    send_event(&mut protocol, &Event::Running)?;
    let protocol = RefCell::new(protocol);
    match payload {
        WorkerPayload::Raw(spec) => {
            let mut task_changed = |task| {
                let _ = send_event(&mut protocol.borrow_mut(), &Event::TaskChanged { task });
            };
            let result = planner_runtime::core::execute_observed(
                &mut api,
                &spec,
                &NativeSessions,
                &cancel,
                &mut task_changed,
            );
            let mut protocol = protocol.into_inner();
            match result {
                Ok(report) => Ok(send_event(&mut protocol, &Event::Result { report })?),
                Err(error) => {
                    send_event(
                        &mut protocol,
                        &Event::Failure {
                            error: error.to_string(),
                        },
                    )?;
                    Err(error.into())
                }
            }
        }
        WorkerPayload::Daily(request) => {
            let ask = |query: Query, timeout, session: &DynamicSession<'_>| {
                send_event(
                    &mut protocol.borrow_mut(),
                    &Event::Query {
                        request: serde_json::to_value(&query)?,
                    },
                )?;
                let response: Response =
                    serde_json::from_value(session.receive(&replies, timeout)?)?;
                if response.query != query {
                    return Err(invalid("executor reply identity differs"));
                }
                Ok(response.reply)
            };
            let mut notice = |event| {
                let _ = send_event(&mut protocol.borrow_mut(), &event);
            };
            let sessions = NativeSessions;
            let runner = planner_runtime::process::NativeRunner;
            let mut closedown = crate::closedown::Guard::new(
                &request.spec,
                &request.prepared.root,
                &sessions,
                &runner,
            );
            let result = crate::engine::execute_observed(
                &mut api,
                &request,
                &sessions,
                &cancel,
                &mut notice,
                &ask,
            );
            let mut protocol = protocol.into_inner();
            let closed = closedown.finish();
            match result {
                Ok((mut outcome, report)) => {
                    if closed.is_err() {
                        outcome.status = crate::ExecutionStatus::RecoveryRequired;
                        outcome.reason = Some(match outcome.reason.take() {
                            Some(reason) => format!("{reason}; game_client_closedown_failed"),
                            None => "game_client_closedown_failed".into(),
                        });
                    }
                    crate::report::publish_outcome(&request.prepared.root, &outcome)?;
                    Ok(send_event(&mut protocol, &Event::Result { report })?)
                }
                Err(error) => {
                    if crate::engine::mumu_identity_unavailable(&error) {
                        send_event(&mut protocol, &Event::MuMuIdentityUnavailable)?;
                    }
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
    }
}
