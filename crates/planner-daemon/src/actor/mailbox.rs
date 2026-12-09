//! Actor requests and subscriptions shared by control transports.
use super::maintenance_control;
use crate::daily::DailyFailure;
use crate::protocol::{ApiError, Code, Reply, Request};
use crate::random_id;
use crate::runtime::Prepared;
use planner_core::state::Event;
use planner_runtime::cancellation::Cancellation;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Handle {
    pub sender: SyncSender<Message>,
    pub stopped: Arc<Cancellation>,
}
pub enum Message {
    Wake,
    RecoveryDone(String, bool),
    EmulatorStartupDone,
    BossKey,
    BossKeyDone(bool, bool),
    Log(planner_core::state::logs::LogRecord),
    Rpc(Request, SyncSender<Reply>),
    WeComCommand(
        Box<crate::integrations::Command>,
        tokio::sync::oneshot::Sender<Option<Reply>>,
    ),
    SubscribeLogs(
        String,
        SyncSender<std::result::Result<Receiver<()>, ApiError>>,
    ),
    UnsubscribeLogs(String),
    Subscribe(
        String,
        u64,
        SyncSender<std::result::Result<Subscription, ApiError>>,
    ),
    Unsubscribe(String),
    Prepared(String, Box<std::result::Result<Prepared, String>>),
    DailyPrepared(String, Box<std::result::Result<Prepared, DailyFailure>>),
    RosterObserved(
        String,
        String,
        u64,
        Box<std::result::Result<skland_api::CharacterInfo, String>>,
    ),
    SklandCheckinDone(
        String,
        String,
        i64,
        std::result::Result<crate::skland_checkin::ProfileCheckinOutcome, String>,
    ),
    ArkGachaDone(
        String,
        String,
        i64,
        std::result::Result<crate::arkgacha::UploadOutcome, String>,
    ),
    AccountObserved(String, std::result::Result<Value, String>),
    MaintenanceDone(
        String,
        Box<std::result::Result<crate::maintenance::Outcome, String>>,
    ),
    MaintenanceBarrier(
        String,
        Box<maintenance_control::Barrier>,
        Instant,
        crossbeam_channel::Sender<bool>,
    ),
    QueryDone(SyncSender<Reply>, Reply),
    Drain(bool, bool),
}
pub struct Subscription {
    pub backlog: Vec<Event>,
    pub receiver: Receiver<Event>,
    pub(super) id: String,
    pub(super) sender: SyncSender<Message>,
    pub(super) alive: Arc<AtomicBool>,
}
impl Drop for Subscription {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.sender.try_send(Message::Unsubscribe(self.id.clone()));
    }
}
impl Handle {
    pub fn call(&self, request: Request) -> Reply {
        let (tx, rx) = mpsc::sync_channel(1);
        self.sender
            .try_send(Message::Rpc(request, tx))
            .map_err(|_| ApiError::new(Code::Busy, "control queue is full"))?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(reply) => reply,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(ApiError::new(
                Code::DeadlineExceeded,
                "control request timed out",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ApiError::new(
                Code::Unavailable,
                "control actor is unavailable",
            )),
        }
    }
    pub fn subscribe_logs(&self, id: String) -> std::result::Result<Receiver<()>, ApiError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.sender
            .try_send(Message::SubscribeLogs(id, tx))
            .map_err(|_| ApiError::new(Code::Busy, "control queue is full"))?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(ApiError::new(
                Code::DeadlineExceeded,
                "log subscription timed out",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ApiError::new(
                Code::Unavailable,
                "control actor is unavailable",
            )),
        }
    }
    pub fn subscribe(&self, after: u64) -> std::result::Result<Subscription, ApiError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.sender
            .try_send(Message::Subscribe(random_id(), after, tx))
            .map_err(|_| ApiError::new(Code::Busy, "control queue is full"))?;
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(ApiError::new(
                Code::DeadlineExceeded,
                "event subscription timed out",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(ApiError::new(
                Code::Unavailable,
                "control actor is unavailable",
            )),
        }
    }
}
pub(super) fn wake_actor(sender: &SyncSender<Message>) -> planner_runtime::worker::Wake {
    let sender = sender.clone();
    Arc::new(move || {
        // A full queue will already wake the actor, which drains ready work.
        let _ = sender.try_send(Message::Wake);
    })
}
