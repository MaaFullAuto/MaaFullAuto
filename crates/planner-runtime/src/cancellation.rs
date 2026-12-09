//! Cooperative cancellation that wakes every waiter.
use crossbeam_channel::{Receiver, Sender};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub struct Cancellation {
    cancelled: AtomicBool,
    yield_requested: std::sync::OnceLock<std::time::Instant>,
    signal: Mutex<Option<Sender<()>>>,
    receiver: Receiver<()>,
    async_signal: tokio::sync::Notify,
    #[cfg(windows)]
    event: std::sync::OnceLock<std::io::Result<crate::process::WaitEvent>>,
}

impl Default for Cancellation {
    fn default() -> Self {
        let (sender, receiver) = crossbeam_channel::bounded(0);
        Self {
            cancelled: AtomicBool::new(false),
            yield_requested: std::sync::OnceLock::new(),
            signal: Mutex::new(Some(sender)),
            receiver,
            async_signal: tokio::sync::Notify::new(),
            #[cfg(windows)]
            event: std::sync::OnceLock::new(),
        }
    }
}

impl Cancellation {
    pub fn new() -> Self {
        Self::default()
    }

    /// A scheduler yield is observed only at business checkpoints.
    pub fn request_yield(&self) {
        self.yield_requested.get_or_init(std::time::Instant::now);
    }
    pub fn should_yield(&self) -> bool {
        self.yield_requested.get().is_some()
    }

    pub(crate) fn yield_requested_at(&self) -> Option<std::time::Instant> {
        self.yield_requested.get().copied()
    }

    pub fn cancel(&self) {
        if !self.cancelled.swap(true, Ordering::AcqRel) {
            self.signal.lock().unwrap().take();
            self.async_signal.notify_waiters();
            #[cfg(windows)]
            if let Some(Ok(event)) = self.event.get() {
                event.signal();
            }
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// This receiver disconnects when cancelled, waking all synchronous waiters.
    pub fn signal(&self) -> &Receiver<()> {
        &self.receiver
    }

    pub fn wait(&self, delay: Duration) -> bool {
        self.is_cancelled()
            || matches!(
                self.receiver.recv_timeout(delay),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected)
            )
    }

    pub async fn cancelled(&self) {
        let notified = self.async_signal.notified();
        if !self.is_cancelled() {
            notified.await;
        }
    }

    #[cfg(windows)]
    pub fn event(&self) -> std::io::Result<&crate::process::WaitEvent> {
        let event = self
            .event
            .get_or_init(crate::process::WaitEvent::new)
            .as_ref()
            .map_err(|error| {
                std::io::Error::from_raw_os_error(error.raw_os_error().unwrap_or(1))
            })?;
        if self.is_cancelled() {
            event.signal();
        }
        Ok(event)
    }
}
