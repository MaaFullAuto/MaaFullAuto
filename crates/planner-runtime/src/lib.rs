//! External runtime adapters. No business success is inferred from Core completion.
pub mod apk;
pub mod cache;
pub mod cancellation;
pub mod core;
pub mod device;
mod game_delta;
pub mod game_update;
mod gpu;
pub mod http;
pub mod mumu;
pub mod news;
pub mod platform;
pub mod process;
pub mod snapshots;
#[cfg(windows)]
pub mod win_security;
pub mod worker;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Runtime(String),
    #[error("cancelled")]
    Cancelled,
    #[error("HTTP source status {status}")]
    HttpStatus {
        status: u16,
        retry_after: Option<String>,
    },
    #[error("MuMu instance {0} is not running; daemon cannot start emulators")]
    NotRunning(u32),
    #[error("cannot verify MuMu session identity: {process} (PID {pid}), unavailable {field}")]
    MuMuIdentityUnavailable {
        process: &'static str,
        pid: u32,
        field: &'static str,
    },
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("{0}")]
    Http(#[from] reqwest::Error),
}
pub type Result<T> = std::result::Result<T, Error>;
pub fn require_windows() -> Result<()> {
    if !cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        return Err(Error::Invalid(
            "production runtime requires native Windows x64; WSL is development-only".into(),
        ));
    }
    Ok(())
}
