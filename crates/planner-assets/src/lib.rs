//! Explicit Windows asset preparation. Exported art is never game evidence.
use planner_runtime::cancellation::Cancellation;
mod apk;
pub mod catalog;
pub mod index;
pub mod navigation;
pub mod prepare;
pub mod roi;
mod safe;
pub mod selection;
pub use prepare::{Exporter, NativeExporter, Options, Prepared, SnapshotPin, prepare};
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("asset operation cancelled")]
    Cancelled,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Runtime(#[from] planner_runtime::Error),
    #[error(transparent)]
    Planning(#[from] planner_planning::Error),
    #[error(transparent)]
    Zip(#[from] zip::result::ZipError),
    #[error(transparent)]
    Image(#[from] image::ImageError),
}
pub type Result<T> = std::result::Result<T, Error>;
fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
pub fn sha256(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}
pub(crate) fn check(cancel: &Cancellation) -> Result<()> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}
pub(crate) fn get(
    client: &dyn planner_runtime::http::Client,
    url: &str,
    limit: u64,
    cancel: &Cancellation,
    exact: bool,
) -> Result<Vec<u8>> {
    get_with_timeout(
        client,
        url,
        limit,
        cancel,
        exact,
        std::time::Duration::from_secs(30),
    )
}
pub(crate) fn get_with_timeout(
    client: &dyn planner_runtime::http::Client,
    url: &str,
    limit: u64,
    cancel: &Cancellation,
    exact: bool,
    timeout: std::time::Duration,
) -> Result<Vec<u8>> {
    use std::io::Write;
    check(cancel)?;
    struct Sink<'a> {
        data: Vec<u8>,
        limit: u64,
        cancel: &'a Cancellation,
    }
    impl Write for Sink<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            if self.cancel.is_cancelled() || self.data.len() as u64 + data.len() as u64 > self.limit
            {
                return Err(std::io::Error::other(
                    "asset cancelled or response budget exceeded",
                ));
            }
            self.data.extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut request = planner_runtime::http::Request::get(url, limit);
    request.required_status = Some(200);
    request.exact_url = exact;
    request.timeout = timeout;
    let mut sink = Sink {
        data: vec![],
        limit,
        cancel,
    };
    let response = client.download(&request, &mut sink);
    check(cancel)?;
    let response = response?;
    if response.status != 200
        || (exact && response.url != url)
        || !response.url.starts_with("https://")
    {
        return Err(invalid("unexpected asset response status or origin"));
    }
    Ok(sink.data)
}
