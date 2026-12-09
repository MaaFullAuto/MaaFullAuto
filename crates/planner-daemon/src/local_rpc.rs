//! Local non-actor RPC handlers (HTTP thread) and Windows daemon launch helper.
#![cfg(windows)]

use crate::config_view::{
    check_fields, check_paths, error, initialize_config, invalid, invalid_online_configuration,
    string,
};
use crate::protocol::{ApiError, Code, Reply, Request};
use planner_core::config::{self, Snapshot};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

fn unavailable() -> ApiError {
    error(
        Code::Unavailable,
        "backend unavailable; inspect actual daemon state",
    )
}

fn sibling(name: &str) -> Result<PathBuf, ApiError> {
    Ok(std::env::current_exe()
        .map_err(|_| unavailable())?
        .parent()
        .ok_or_else(unavailable)?
        .join(name))
}

fn call_actor(actor: &crate::actor::Handle, method: &str, params: Value) -> Reply {
    actor.call(Request {
        request_id: crate::random_id(),
        method: method.into(),
        params,
    })
}

fn load_online_configuration(
    config_path: &Path,
    actor: &crate::actor::Handle,
) -> Result<Snapshot, ApiError> {
    let response = call_actor(actor, "config.get", json!({}))?;
    if response["config_path"]
        .as_str()
        .is_none_or(|path| !path.eq_ignore_ascii_case(&config_path.to_string_lossy()))
    {
        return Err(error(
            Code::Conflict,
            "daemon uses a different configuration path",
        ));
    }
    if response["valid"] != true {
        return Err(invalid_online_configuration());
    }
    let documents = config::workspace::Documents::for_files(
        config_path,
        response["toml"].as_str().ok_or_else(invalid)?,
        Some(serde_json::from_value(response["profiles"].clone()).map_err(|_| invalid())?),
    )?;
    let mut snapshot = Snapshot::from_documents(&documents, config_path).map_err(|_| invalid())?;
    snapshot.revision = response["revision"].as_str().ok_or_else(invalid)?.into();
    Ok(snapshot)
}

pub(crate) fn online(
    request: Request,
    options: &crate::Options,
    actor: &crate::actor::Handle,
) -> Reply {
    if request.request_id.is_empty()
        || request.request_id.len() > 200
        || !request.params.is_object()
    {
        return Err(invalid());
    }
    check_paths(&options.config, &options.state_dir)?;
    match request.method.as_str() {
        "startup.get" | "startup.set" => startup(
            &request.method,
            &request.params,
            &options.config,
            &options.state_dir,
        ),
        "account.authenticate" => {
            check_fields(
                &request.params,
                &["profile", "phone", "password", "existing"],
            )?;
            let snapshot = load_online_configuration(&options.config, actor)?;
            verify_auth(&request.params, &snapshot, &options.config)
        }
        "account.reveal_log" => {
            check_fields(&request.params, &["profile", "path", "offset"])?;
            let params = json!({
                "profile": request.params["profile"],
                "offset": request.params["offset"].as_u64().unwrap_or(0),
            });
            let history = call_actor(actor, "account.history", params)?;
            let target = string(&request.params, "path")?;
            let allowed = history["history"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|item| item["callbackLogs"].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .any(|path| path == target);
            if !allowed {
                return Err(error(Code::NotFound, "log path is not in account history"));
            }
            let path = Path::new(target);
            if !path.is_file() || planner_runtime::cache::reject_reparse(path).is_err() {
                return Err(error(Code::NotFound, "log file is no longer available"));
            }
            reveal_log(target).map_err(|_| error(Code::Unavailable, "Windows 无法打开目标。"))?;
            Ok(json!({"revealed": true}))
        }
        _ => Err(invalid()),
    }
}

fn verify_auth(params: &Value, snapshot: &Snapshot, config_path: &Path) -> Reply {
    use crate::auth_helper::{self, Code as AuthCode, Response};

    let profile = string(params, "profile")?;
    let existing = params
        .get("existing")
        .map(|v| v.as_bool().ok_or_else(invalid))
        .transpose()?
        .unwrap_or(false);
    let profiles = &snapshot.config.profiles;
    if existing && !profiles.iter().any(|account| account.name == profile)
        || !existing
            && profiles
                .iter()
                .any(|account| account.name.to_lowercase() == profile.to_lowercase())
    {
        return Err(error(
            Code::Conflict,
            "profile name changed or is already in use",
        ));
    }
    let input = json!({
        "phone": params["phone"],
        "password": params["password"],
        "profile": profile,
        "replace_existing": existing,
        "auth_dir": snapshot.config.skland.auth_dir,
    })
    .to_string();
    let result = auth_helper::read_request(input.as_bytes()).and_then(|request| {
        auth_helper::authenticate_checked(
            request,
            Default::default(),
            auth_helper::AUTH_TIMEOUT,
            || {
                let current = Snapshot::load(config_path).map_err(|_| AuthCode::Storage)?;
                if snapshot.revision == current.revision {
                    Ok(())
                } else {
                    Err(AuthCode::Conflict)
                }
            },
        )
    });
    match result {
        Ok(Response::Success {
            profile, auth_path, ..
        }) => Ok(json!({"profile": profile, "auth_path": auth_path})),
        Ok(Response::Failure { error: failure, .. }) => {
            Err(error(Code::Unavailable, failure.message))
        }
        Err(failure) => Err(error(
            match failure {
                AuthCode::InvalidRequest => Code::InvalidRequest,
                AuthCode::Authentication => Code::Unauthorized,
                AuthCode::Timeout => Code::DeadlineExceeded,
                AuthCode::Busy => Code::Busy,
                AuthCode::Conflict => Code::Conflict,
                AuthCode::Storage => Code::Unavailable,
            },
            failure.message(),
        )),
    }
}

fn reveal_log(path: &str) -> crate::Result<()> {
    planner_runtime::platform::current_host()
        .reveal_in_file_manager(Path::new(path))
        .map_err(|_| "当前系统无法打开目标。".into())
}

fn startup(method: &str, params: &Value, config_path: &Path, state_dir: &Path) -> Reply {
    let enabled = if method == "startup.set" {
        check_fields(params, &["enabled"])?;
        Some(params["enabled"].as_bool().ok_or_else(invalid)?)
    } else {
        check_fields(params, &[])?;
        None
    };
    let _management = crate::security::OwnerLock::management().map_err(|_| {
        error(
            Code::Conflict,
            "another client is changing local configuration; retry",
        )
    })?;
    let executable = sibling("planner-daemon.exe")?;
    let status = match enabled {
        Some(enabled) => crate::service::startup::set(&executable, config_path, state_dir, enabled),
        None => crate::service::startup::get(&executable, config_path, state_dir),
    }
    .map_err(|failure| match failure {
        crate::service::Error::Invalid(message) => error(Code::InvalidRequest, &message),
        crate::service::Error::Conflict(message) => error(Code::Conflict, &message),
        other => error(Code::Unavailable, &other.to_string()),
    })?;
    Ok(json!({"enabled": status.enabled, "writable": status.writable}))
}

fn call_status(state_dir: &Path) -> Reply {
    let v = crate::client::call(
        state_dir,
        "daemon.status",
        json!({}),
        Duration::from_secs(120),
    )
    .map_err(|_| unavailable())?;
    if v["ok"] == true {
        Ok(v["result"].clone())
    } else {
        Err(serde_json::from_value(v["error"].clone()).unwrap_or_else(|_| unavailable()))
    }
}

fn spawn_detached(
    config_path: &Path,
    state_dir: &Path,
    web_port: Option<u16>,
) -> Result<crate::security::Handle, ApiError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Threading::*;
    let exe = sibling("planner-daemon.exe")?;
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let app = wide(exe.as_os_str());
    let mut args = vec![
        exe.to_string_lossy().into_owned(),
        "run".into(),
        "--config".into(),
        config_path.to_string_lossy().into_owned(),
        "--state-dir".into(),
        state_dir.to_string_lossy().into_owned(),
    ];
    if let Some(port) = web_port {
        args.extend(["--web-port".into(), port.to_string()]);
    }
    let args = args
        .iter()
        .map(|s| crate::service::quote_argument(s))
        .collect::<Vec<_>>()
        .join(" ");
    let mut command = wide(std::ffi::OsStr::new(&args));
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // No inherited handles: caller pipes must close when this launcher exits.
    if unsafe {
        CreateProcessW(
            app.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process,
        )
    } == 0
    {
        return Err(unavailable());
    }
    drop(crate::security::Handle(process.hThread));
    Ok(crate::security::Handle(process.hProcess))
}

pub fn start_daemon(config_path: &Path, state_dir: &Path, web_port: Option<u16>) -> Value {
    let reply = (|| -> Reply {
        check_paths(config_path, state_dir)?;
        let _management = crate::security::OwnerLock::management().map_err(|_| {
            error(
                Code::Conflict,
                "another client is changing local configuration; retry",
            )
        })?;
        let owner = crate::security::OwnerLock::try_acquire().map_err(|_| unavailable())?;
        if owner.is_none() {
            let mut status = call_status(state_dir)?;
            status["running"] = true.into();
            return Ok(status);
        }
        if !config_path.exists() {
            initialize_config(config_path, None)?;
        }
        Snapshot::load(config_path)
            .map_err(|_| error(Code::InvalidConfig, "valid configuration required"))?;
        crate::security::checked_directory(state_dir).map_err(|_| unavailable())?;
        drop(owner);
        use planner_runtime::process::{DirectoryChanges, wait_handles};
        let changes = DirectoryChanges::watch_ancestor(state_dir).map_err(|_| unavailable())?;
        let child = spawn_detached(config_path, state_dir, web_port)?;
        let handles = [child.0, changes.handle()];
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        loop {
            if let Ok(mut status) = call_status(state_dir) {
                status["running"] = true.into();
                return Ok(status);
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            match wait_handles(&handles, Some(remaining)).map_err(|_| unavailable())? {
                Some(0) => return Err(unavailable()),
                Some(_) if !remaining.is_zero() => changes.rearm().map_err(|_| unavailable())?,
                _ => {
                    return Err(error(
                        Code::DeadlineExceeded,
                        "daemon did not become ready; inspect status",
                    ));
                }
            }
        }
    })();
    match reply {
        Ok(result) => json!({"ok": true, "result": result}),
        Err(error) => json!({"ok": false, "error": error}),
    }
}
