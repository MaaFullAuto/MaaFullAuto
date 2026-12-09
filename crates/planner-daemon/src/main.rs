use planner_daemon::{Options, Result};
use std::{path::PathBuf, time::Duration};
fn main() {
    let result = main_inner();
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("planner-daemon: {error}");
            std::process::exit(1);
        }
    }
}
fn run_auth_stdin() -> i32 {
    use planner_daemon::auth_helper::{self, Code, Response};
    use std::io::Write;
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(|| {
        if std::env::args_os().len() != 2 {
            return Response::failure(Code::InvalidRequest);
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let _ = sender.send(auth_helper::read_request(std::io::stdin().lock()));
        });
        match receiver.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(request)) => {
                auth_helper::authenticate(request, Default::default(), auth_helper::AUTH_TIMEOUT)
                    .unwrap_or_else(Response::failure)
            }
            Ok(Err(code)) => Response::failure(code),
            Err(_) => Response::failure(Code::Timeout),
        }
    })
    .unwrap_or_else(|_| Response::failure(Code::Storage));
    let mut output = std::io::stdout().lock();
    let _ = serde_json::to_writer(&mut output, &result);
    let _ = output.write_all(b"\n");
    0
}

fn main_inner() -> Result<i32> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--probe-ui") {
        let mut iter = args.into_iter().skip(1).peekable();
        if iter.peek().is_some_and(|arg| arg == "--help") {
            println!("{}", planner_execution::probe::USAGE);
            return Ok(0);
        }
        let command = match planner_execution::probe::parse(iter) {
            Ok(command) => command,
            Err(error) => {
                eprintln!("{error}\n{}", planner_execution::probe::USAGE);
                return Ok(2);
            }
        };
        planner_execution::probe::run(command)?;
        return Ok(0);
    }
    if args.first().is_some_and(|arg| arg == "auth") {
        return Ok(run_auth_stdin());
    }
    if args
        .first()
        .is_some_and(|arg| arg == "--probe" || arg == "--request")
    {
        if let Some((request, event_pipe)) = planner_runtime::worker::arguments()? {
            planner_execution::worker::worker_main(&request, &event_pipe)?;
        }
        return Ok(0);
    }
    let command = args
        .first()
        .and_then(|s| s.to_str())
        .ok_or("expected start, stop, restart, run, or ctl")?
        .to_owned();
    args.remove(0);
    let mut config = None;
    let mut state = None;
    let mut params = serde_json::json!({});
    let mut timeout = None;
    let mut method = None;
    let mut web_port = None;
    #[cfg(windows)]
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        let value = args[index].to_str().ok_or("nonUTF8 argument")?;
        if value == "--force" && command == "stop" {
            #[cfg(windows)]
            {
                force = true;
            }
            index += 1;
        } else if matches!(
            value,
            "--config" | "--state-dir" | "--params" | "--timeout" | "--web-port"
        ) {
            let next = args.get(index + 1).ok_or("missing option value")?;
            match value {
                "--config" => config = Some(PathBuf::from(next)),
                "--state-dir" => state = Some(PathBuf::from(next)),
                "--params" => params = serde_json::from_str(next.to_str().ok_or("nonUTF8 JSON")?)?,
                "--timeout" => {
                    timeout = Some(next.to_str().ok_or("invalid timeout")?.parse::<u64>()?)
                }
                "--web-port" => {
                    web_port = Some(next.to_str().ok_or("invalid Web port")?.parse::<u16>()?)
                }
                _ => {}
            }
            index += 2;
        } else if command == "ctl" && method.is_none() {
            method = Some(value.to_owned());
            index += 1;
        } else {
            return Err("unexpected arguments".into());
        }
    }

    if matches!(command.as_str(), "start" | "stop" | "restart") {
        #[cfg(windows)]
        return lifecycle(
            &command,
            config,
            state,
            web_port,
            force,
            Duration::from_secs(timeout.unwrap_or(if force { 120 } else { 86400 })),
        );
        #[cfg(not(windows))]
        return Err("native Windows daemon required".into());
    }
    let state = state.ok_or("--state-dir is required")?;
    if !state.is_absolute() {
        return Err("absolute state directory required".into());
    }
    match command.as_str() {
        "run" => {
            let options = Options {
                config: config.ok_or("--config is required")?,
                state_dir: state,
                web_port,
                web_address: None,
            };
            let code = planner_daemon::transport::run(options.clone(), None)?;
            if code == 75 {
                let mut child = std::process::Command::new(std::env::current_exe()?);
                child
                    .arg("run")
                    .arg("--config")
                    .arg(&options.config)
                    .arg("--state-dir")
                    .arg(&options.state_dir)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                if let Some(port) = web_port {
                    child.arg("--web-port").arg(port.to_string());
                }
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    child.creation_flags(0x08000000);
                }
                child.spawn()?;
            }
            Ok(code)
        }
        "ctl" => {
            let result = planner_daemon::client::call(
                &state,
                &method.ok_or("method required")?,
                params,
                Duration::from_secs(timeout.unwrap_or(120)),
            )?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(
                if result.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
                    0
                } else {
                    1
                },
            )
        }
        _ => Err("expected start, stop, restart, run, or ctl".into()),
    }
}

#[cfg(windows)]
fn lifecycle(
    command: &str,
    config: Option<PathBuf>,
    state: Option<PathBuf>,
    web_port: Option<u16>,
    force: bool,
    timeout: Duration,
) -> Result<i32> {
    use serde_json::json;
    use std::time::Instant;
    let default_dir = || -> Result<PathBuf> {
        Ok(
            PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("LOCALAPPDATA is missing")?)
                .join("MAA Full Auto"),
        )
    };
    let config = match config {
        Some(path) => path,
        None => default_dir()?.join("config.toml"),
    };
    let state = match state {
        Some(path) => path,
        None => default_dir()?.join("state"),
    };
    if !config.is_absolute() || !state.is_absolute() {
        return Err("configuration and state paths must be absolute".into());
    }
    let start = Instant::now();
    let endpoint = if command == "start" {
        None
    } else {
        planner_daemon::client::lifecycle_endpoint(&state, timeout.min(Duration::from_secs(300)))?
    };
    let timeout = timeout.saturating_sub(start.elapsed());
    let reply = if command == "start" || (command == "restart" && endpoint.is_none()) {
        planner_daemon::local_rpc::start_daemon(&config, &state, web_port)
    } else if command == "stop" && endpoint.is_none() {
        json!({"ok":true,"result":{"stopped":true}})
    } else {
        planner_daemon::client::call_endpoint(
            &state,
            endpoint.as_ref().ok_or("daemon has no live endpoint")?,
            &format!("daemon.{command}"),
            json!({"force":force}),
            timeout,
        )?
    };
    println!("{}", serde_json::to_string_pretty(&reply)?);
    Ok(if reply["ok"] == true { 0 } else { 1 })
}
