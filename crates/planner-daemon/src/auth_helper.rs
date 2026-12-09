//! One-shot GUI login. Never accepts stored credentials or endpoint overrides.
use crate::security;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use skland_api::{AuthInfo, ClientOptions};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::Duration,
};

pub const MAX_INPUT: u64 = 16_384;
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub phone: String,
    pub password: String,
    pub auth_dir: PathBuf,
    pub profile: String,
    #[serde(default)]
    pub replace_existing: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    InvalidRequest,
    Authentication,
    Timeout,
    Busy,
    Conflict,
    Storage,
}
impl Code {
    pub fn message(self) -> &'static str {
        match self {
            Self::InvalidRequest => "Invalid authentication request.",
            Self::Authentication => {
                "Authentication failed. Check credentials and network, then retry."
            }
            Self::Timeout => "Authentication timed out. Please retry.",
            Self::Busy => "Authentication file is in use. Please retry.",
            Self::Conflict => {
                "Profile or credential conflict. Check the account name and refresh the form."
            }
            Self::Storage => "Private authentication storage is unavailable.",
        }
    }
}
#[derive(Serialize)]
#[serde(untagged)]
pub enum Response {
    Success {
        ok: bool,
        profile: String,
        auth_path: PathBuf,
    },
    Failure {
        ok: bool,
        error: Failure,
    },
}
#[derive(Serialize)]
pub struct Failure {
    pub code: Code,
    pub message: &'static str,
}
impl Response {
    pub fn failure(code: Code) -> Self {
        Self::Failure {
            ok: false,
            error: Failure {
                code,
                message: code.message(),
            },
        }
    }
}
pub fn read_request(input: impl Read) -> Result<Request, Code> {
    let mut bytes = Vec::new();
    input
        .take(MAX_INPUT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Code::InvalidRequest)?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(Code::InvalidRequest);
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| Code::InvalidRequest)?;
    validate(&request)?;
    Ok(request)
}
fn validate(request: &Request) -> Result<(), Code> {
    if !planner_core::config::valid_profile_name(&request.profile)
        || !request.auth_dir.is_absolute()
        || !request
            .auth_dir
            .components()
            .any(|c| matches!(c, Component::Normal(_)))
        || request
            .auth_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || request.password.is_empty()
        || request.password.len() > 4096
    {
        return Err(Code::InvalidRequest);
    }
    #[cfg(windows)]
    if request
        .auth_dir
        .components()
        .any(|component| match component {
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                name.ends_with(['.', ' '])
                    || name.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c))
            }
            _ => false,
        })
    {
        return Err(Code::InvalidRequest);
    }
    #[cfg(windows)]
    if !matches!(request.auth_dir.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return Err(Code::InvalidRequest);
    }
    AuthInfo {
        phone: Some(request.phone.clone()),
        password: Some(request.password.clone()),
        ..Default::default()
    }
    .validate()
    .map_err(|_| Code::InvalidRequest)
}
fn directory(path: &Path) -> Result<(), Code> {
    // Check before creation as well as after: create_dir_all must not follow a junction.
    let existing = path.ancestors().find(|p| p.exists()).ok_or(Code::Storage)?;
    planner_runtime::cache::reject_reparse(existing).map_err(|_| Code::Storage)?;
    fs::create_dir_all(path).map_err(|_| Code::Storage)?;
    planner_runtime::cache::reject_reparse(path).map_err(|_| Code::Storage)?;
    security::protect(path).map_err(|_| Code::Storage)
}
fn check_target(path: &Path, replace_existing: bool) -> Result<(), Code> {
    match fs::symlink_metadata(path) {
        Ok(meta) if replace_existing && meta.is_file() => {
            planner_runtime::cache::reject_reparse(path).map_err(|_| Code::Storage)
        }
        Ok(_) => Err(Code::Conflict),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(Code::Storage),
    }
}
/// Options are injectable for fixture tests only; the executable always uses defaults.
pub fn authenticate(
    request: Request,
    options: ClientOptions,
    timeout: Duration,
) -> Result<Response, Code> {
    authenticate_checked(request, options, timeout, || Ok(()))
}
pub(crate) fn authenticate_checked(
    request: Request,
    options: ClientOptions,
    timeout: Duration,
    check_profile: impl FnOnce() -> Result<(), Code>,
) -> Result<Response, Code> {
    validate(&request)?;
    directory(&request.auth_dir)?;
    let path = request.auth_dir.join(format!("{}.json", request.profile));
    let lock_path =
        planner_core::config::credentials::lock_path(&request.auth_dir, &request.profile);
    match fs::symlink_metadata(&lock_path) {
        Ok(_) => planner_runtime::cache::reject_reparse(&lock_path).map_err(|_| Code::Storage)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(Code::Storage),
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|_| Code::Storage)?;
    planner_runtime::cache::reject_reparse(&lock_path).map_err(|_| Code::Storage)?;
    security::protect(&lock_path).map_err(|_| Code::Storage)?;
    lock.try_lock_exclusive().map_err(|e| {
        if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
            Code::Busy
        } else {
            Code::Storage
        }
    })?;
    check_profile()?;
    check_target(&path, request.replace_existing)?;
    let mut auth = AuthInfo {
        phone: Some(request.phone),
        password: Some(request.password),
        ..Default::default()
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Code::Storage)?;
    runtime.block_on(async {
        tokio::time::timeout(timeout, auth.full_auth(options))
            .await
            .map_err(|_| Code::Timeout)?
            .map_err(|error| match error {
                skland_api::Error::Http(error) if error.is_timeout() => Code::Timeout,
                _ => Code::Authentication,
            })?;
        Ok::<(), Code>(())
    })?;
    auth.validate().map_err(|_| Code::Authentication)?;
    let bytes = serde_json::to_vec(&auth).map_err(|_| Code::Storage)?;
    let mut pending =
        tempfile::NamedTempFile::new_in(&request.auth_dir).map_err(|_| Code::Storage)?;
    security::protect(pending.path()).map_err(|_| Code::Storage)?;
    pending.write_all(&bytes).map_err(|_| Code::Storage)?;
    pending.as_file().sync_all().map_err(|_| Code::Storage)?;
    planner_runtime::cache::reject_reparse(&request.auth_dir).map_err(|_| Code::Storage)?;
    let published = if request.replace_existing {
        pending.persist(&path)
    } else {
        pending.persist_noclobber(&path)
    };
    published.map_err(|e| {
        if e.error.kind() == std::io::ErrorKind::AlreadyExists {
            Code::Conflict
        } else {
            Code::Storage
        }
    })?;
    Ok(Response::Success {
        ok: true,
        profile: request.profile,
        auth_path: path,
    })
}
