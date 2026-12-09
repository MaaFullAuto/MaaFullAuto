//! Skland authentication, request signing, and Arknights account observations.
//! No account access occurs until an explicit async client method is called.
pub mod arkgacha;
mod client;
pub mod device;
mod model;
pub use arkgacha::{
    ArkGachaOutcome, DEFAULT_ARKGACHA_BASE, DEFAULT_ENDGACHA_BASE, EndGachaOutcome,
};
pub use client::*;
pub use model::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid authentication: {0}")]
    Auth(&'static str),
    #[error("Skland {service} error {code} (HTTP {http_status})")]
    Api {
        service: &'static str,
        code: i64,
        http_status: u16,
    },
    #[error("HTTP transport failed")]
    Http(#[source] reqwest::Error),
    #[error("invalid response field: {0}")]
    Data(String),
    #[error("cryptographic operation failed: {0}")]
    Crypto(&'static str),
    #[error("authentication file I/O failed")]
    Io(#[from] std::io::Error),
    #[error("invalid JSON")]
    Json,
}
impl From<reqwest::Error> for Error {
    fn from(value: reqwest::Error) -> Self {
        Self::Http(value.without_url())
    }
}
pub type Result<T> = std::result::Result<T, Error>;
pub(crate) fn field<'a>(v: &'a serde_json::Value, key: &str) -> Result<&'a serde_json::Value> {
    v.get(key).ok_or_else(|| Error::Data(key.into()))
}
pub(crate) fn string(v: &serde_json::Value, key: &str) -> Result<String> {
    field(v, key)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Data(key.into()))
}
/// The bound applies to decoded chunks (including automatic gzip decoding).
/// Content-Length is only an early rejection; absent or compressed lengths are not trusted.
pub(crate) async fn bounded_json(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<serde_json::Value> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(Error::Data("response exceeds byte budget".into()));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(Error::Data("response exceeds byte budget".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::Json)
}
#[cfg(test)]
mod tests;

impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::Json
    }
}
