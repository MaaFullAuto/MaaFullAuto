//! Independent control client. Never starts a daemon implicitly.
use crate::{Result, transport};
use serde_json::{Value, json};
#[cfg(windows)]
use std::time::Instant;
use std::{io::Read, path::Path, time::Duration};

const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REJECTED_BODY: u64 = 64 * 1024;

fn rejected_error(status: u16, body: &[u8]) -> String {
    if let Ok(value) = serde_json::from_slice::<Value>(body) {
        let code = value.pointer("/error/code").and_then(Value::as_str);
        let message = value.pointer("/error/message").and_then(Value::as_str);
        match (code, message) {
            (Some(code), Some(message)) => {
                return format!("control request rejected (HTTP {status}: {code}: {message})");
            }
            (None, Some(message)) => {
                return format!("control request rejected (HTTP {status}: {message})");
            }
            (Some(code), None) => {
                return format!("control request rejected (HTTP {status}: {code})");
            }
            (None, None) => {}
        }
    }
    format!("control request rejected (HTTP {status})")
}

pub fn request(endpoint: &crate::Endpoint, method: &str, params: Value) -> Result<Value> {
    request_with_timeout(endpoint, method, params, DEFAULT_REQUEST_TIMEOUT)
}

pub fn request_with_timeout(
    endpoint: &crate::Endpoint,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
    endpoint.validate()?;
    let effective_timeout = timeout.max(Duration::from_secs(1));
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(effective_timeout)
        .build()?;
    let mut response = client
        .post(format!("http://{}/rpc", endpoint.address))
        .bearer_auth(&endpoint.token)
        .header("Content-Type", "application/json")
        .body(serde_json::to_vec(
            &json!({"request_id":crate::random_id(),"method":method,"params":params}),
        )?)
        .send()?;
    if response.status() != 200 {
        let status = response.status().as_u16();
        let mut body = Vec::new();
        let _ = response
            .by_ref()
            .take(MAX_REJECTED_BODY)
            .read_to_end(&mut body);
        return Err(rejected_error(status, &body).into());
    }
    let mut bytes = Vec::new();
    response
        .by_ref()
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("control response budget exceeded".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}
pub fn call(state: &Path, method: &str, params: Value, timeout: Duration) -> Result<Value> {
    let path = state.join("control.json");
    let old = transport::endpoint(&path)?;
    call_endpoint(state, &old, method, params, timeout)
}

/// Wait for the daemon that owns this user to publish its endpoint. A previous
/// generation can leave a file behind if it crashes during startup.
#[cfg(windows)]
pub fn lifecycle_endpoint(state: &Path, timeout: Duration) -> Result<Option<crate::Endpoint>> {
    use planner_runtime::process::{DirectoryChanges, wait_handles};
    let changes = DirectoryChanges::watch_ancestor(state)?;
    let owner = crate::security::OwnerLock::owner_handle()?;
    let deadline = Instant::now() + timeout;
    loop {
        if crate::security::OwnerLock::try_acquire()?.is_some() {
            return Ok(None);
        }
        if let Ok(endpoint) = transport::endpoint(&state.join("control.json"))
            && let Ok(process) = OldProcess::open(endpoint.pid, &endpoint.started_at)
            && !process.exited()
        {
            return Ok(Some(endpoint));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("daemon owns this user but no live control endpoint is available".into());
        }
        match wait_handles(&[owner.0, changes.handle()], Some(remaining))? {
            Some(0) => {
                unsafe { windows_sys::Win32::System::Threading::ReleaseMutex(owner.0) };
                return Ok(None);
            }
            Some(_) => changes.rearm()?,
            None => {
                return Err(
                    "daemon owns this user but no live control endpoint is available".into(),
                );
            }
        }
    }
}

pub fn call_endpoint(
    state: &Path,
    old: &crate::Endpoint,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
    #[cfg(not(windows))]
    let _ = state;
    let lifecycle = matches!(method, "daemon.stop" | "daemon.restart");
    #[cfg(windows)]
    let process = lifecycle
        .then(|| OldProcess::open(old.pid, &old.started_at))
        .transpose()?;
    let request_timeout = if lifecycle {
        timeout.min(DEFAULT_REQUEST_TIMEOUT)
    } else {
        timeout
    };
    let response = match request_with_timeout(old, method, params, request_timeout) {
        Ok(response) => response,
        Err(_) if lifecycle => {
            json!({"ok":true,"result":{"generation":old.generation,"acknowledged":false}})
        }
        Err(error) => return Err(error),
    };
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        return Ok(response);
    }
    #[cfg(windows)]
    if let Some(process) = process {
        use planner_runtime::process::{DirectoryChanges, wait_handles};
        let deadline = Instant::now() + timeout;
        if wait_handles(&[process.0.0], Some(timeout))?.is_none() {
            return Err("lifecycle wait timed out; inspect actual daemon state".into());
        }
        if method == "daemon.stop" {
            let acknowledged = response
                .pointer("/result/acknowledged")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let mut response = response;
            response["result"] =
                json!({"generation":old.generation,"stopped":true,"acknowledged":acknowledged});
            return Ok(response);
        } else {
            let changes = DirectoryChanges::watch_ancestor(state)?;
            loop {
                if let Ok(new) = transport::endpoint(&state.join("control.json"))
                    && new.generation != old.generation
                    && let Ok(status) = request_with_timeout(
                        &new,
                        "daemon.status",
                        json!({}),
                        deadline
                            .saturating_duration_since(Instant::now())
                            .min(DEFAULT_REQUEST_TIMEOUT),
                    )
                    && status.get("ok").and_then(Value::as_bool) == Some(true)
                {
                    return Ok(status);
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero()
                    || wait_handles(&[changes.handle()], Some(remaining))?.is_none()
                {
                    return Err("lifecycle wait timed out; inspect actual daemon state".into());
                }
                changes.rearm()?;
            }
        }
    }
    #[cfg(not(windows))]
    if lifecycle {
        return Err("native Windows required".into());
    }
    Ok(response)
}
#[cfg(windows)]
struct OldProcess(crate::security::Handle);
#[cfg(windows)]
impl OldProcess {
    fn open(pid: u32, started_at: &str) -> Result<Self> {
        let handle = unsafe {
            windows_sys::Win32::System::Threading::OpenProcess(
                windows_sys::Win32::System::Threading::SYNCHRONIZATION_SYNCHRONIZE
                    | windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        let handle = crate::security::Handle(handle);
        if chrono::DateTime::parse_from_rfc3339(&crate::security::created_at(&handle)?)?
            != chrono::DateTime::parse_from_rfc3339(started_at)?
        {
            return Err("endpoint process identity is stale".into());
        }
        Ok(Self(handle))
    }
    fn exited(&self) -> bool {
        unsafe {
            windows_sys::Win32::System::Threading::WaitForSingleObject(self.0.0, 0)
                == windows_sys::Win32::Foundation::WAIT_OBJECT_0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_error_preserves_http_status_and_structured_api_error() {
        assert_eq!(
            rejected_error(
                401,
                br#"{"request_id":"","ok":false,"error":{"code":"unauthorized","message":"authentication required"}}"#
            ),
            "control request rejected (HTTP 401: unauthorized: authentication required)"
        );
        assert_eq!(
            rejected_error(
                503,
                br#"{"ok":false,"error":{"code":"busy","message":"connection limit"}}"#
            ),
            "control request rejected (HTTP 503: busy: connection limit)"
        );
        assert_eq!(
            rejected_error(502, b"<html>bad gateway</html>"),
            "control request rejected (HTTP 502)"
        );
    }
}
