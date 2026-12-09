//! Start configured MuMu instances within the daemon's login session.
use super::{Error, Result};
use planner_runtime::mumu::{
    InstanceSummary as Instance, NativeSessions, SessionProbe, locate_root, name_key,
    parse_instance_summaries,
};
use std::{
    collections::BTreeSet,
    io::Write,
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    RemoteDesktop::ProcessIdToSessionId,
    Threading::{CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW},
};

fn invalid(value: impl Into<String>) -> Error {
    Error::Invalid(value.into())
}
fn startup_instances(root: &Path, timeout: Duration) -> Result<Vec<Instance>> {
    use planner_runtime::process::{NativeRunner, ProcessRunner, invocation};
    let mut query = invocation(
        &root.join("nx_main/MuMuManager.exe"),
        &["info", "-v", "all"],
        timeout.min(Duration::from_secs(10)),
    );
    query.max_output = 1024 * 1024;
    let output = NativeRunner.run(&query)?;
    Ok(parse_instance_summaries(&output.stdout)?)
}
fn bound_instance<'a>(name: &str, all: &'a [Instance]) -> Result<&'a Instance> {
    let wanted = name_key(name);
    let found: Vec<_> = all
        .iter()
        .filter(|instance| name_key(&instance.name) == wanted)
        .collect();
    if let [instance] = found.as_slice() {
        Ok(instance)
    } else {
        Err(invalid(format!(
            "{} requires one unique MuMu name; found {}",
            name,
            found.len()
        )))
    }
}

fn launch_args(instance: &Instance) -> [String; 4] {
    [
        "control".into(),
        "-v".into(),
        instance.index.to_string(),
        "launch".into(),
    ]
}

fn needs_launch(instance: &Instance, all: &[Instance]) -> Result<bool> {
    all.iter()
        .find(|i| i.index == instance.index && i.name == instance.name)
        .map(|current| !current.running)
        .ok_or_else(|| invalid("MuMu identity changed before launch"))
}

fn startup_marker() -> Result<PathBuf> {
    let local =
        std::env::var_os("LOCALAPPDATA").ok_or_else(|| invalid("LOCALAPPDATA unavailable"))?;
    Ok(PathBuf::from(local)
        .join("MAA Full Auto")
        .join("mumu-startup-pending.jsonl"))
}

fn require_settled_startup(marker: &Path) -> Result<()> {
    if marker.try_exists()? {
        return Err(Error::Unsettled(format!(
            "launch outcome unknown; inspect {}",
            marker.display()
        )));
    }
    Ok(())
}

/// Persist the uncertainty before sending launch. Only a confirmed exit and
/// matching running instance permit another launch.
fn guarded_launch(
    marker: &Path,
    instance: &Instance,
    mut command: Command,
    timeout: Duration,
    stopping: &impl Fn() -> bool,
    observed_running: impl Fn(Duration) -> Result<bool>,
) -> Result<()> {
    let mut record = std::fs::File::create_new(marker)?;
    let prepare = (|| -> Result<()> {
        writeln!(
            record,
            "{}",
            serde_json::json!({
                "daemon_pid": std::process::id(), "instance": instance, "manager": command.get_program().to_string_lossy()
            })
        )?;
        record.sync_all()?;
        Ok(())
    })();
    if prepare.is_err() || stopping() {
        drop(record);
        std::fs::remove_file(marker)?;
        return prepare;
    }
    let mut child = match command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            drop(record);
            std::fs::remove_file(marker)?;
            return Err(error.into());
        }
    };
    let pid = child.id();
    let unknown = |detail: String| {
        Error::Unsettled(format!(
            "launch instance {} (manager PID {pid}): {detail}; inspect {}",
            instance.index,
            marker.display()
        ))
    };
    writeln!(record, "{{\"manager_pid\":{pid}}}")
        .and_then(|_| record.sync_all())
        .map_err(|e| unknown(e.to_string()))?;
    drop(record);
    let deadline = Instant::now() + timeout;
    if planner_runtime::process::wait_handles(&[child.as_raw_handle()], Some(timeout))
        .map_err(|error| unknown(error.to_string()))?
        .is_none()
    {
        return Err(unknown("launch completion unconfirmed".into()));
    }
    let status = child.wait().map_err(|error| unknown(error.to_string()))?;
    if !status.success() {
        return Err(unknown(format!("manager exited with {status}")));
    }
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(unknown("launch completion unconfirmed".into()));
        }
        if observed_running(remaining).map_err(|e| unknown(e.to_string()))? {
            std::fs::remove_file(marker)?;
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(500)));
    }
}

/// Called once at daemon startup, before work is admitted.
pub fn launch_bound_mumu(
    config: &planner_core::config::Config,
    stopping: impl Fn() -> bool,
) -> Result<()> {
    if stopping() || !config.profiles.iter().any(|profile| profile.enabled) {
        return Ok(());
    }
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if session == 0 {
        return Err(invalid("MuMu 自动启动需要 Windows 用户登录会话。"));
    }
    let marker = startup_marker()?;
    require_settled_startup(&marker)?;
    let root = locate_root(config.mumu.path.as_deref())?;
    let manager = root.join("nx_main/MuMuManager.exe");
    planner_runtime::cache::reject_reparse_existing_ancestors(&manager)?;
    if !manager.is_file() {
        return Err(invalid("MuMu installation has no manager executable"));
    }
    let all = startup_instances(&root, Duration::from_secs(10))?;
    let mut errors = request_bound_instances(config, &all, &stopping, |instance| {
        if !needs_launch(
            instance,
            &startup_instances(&root, Duration::from_secs(10))?,
        )? || stopping()
        {
            return Ok(());
        }
        std::fs::create_dir_all(marker.parent().unwrap())?;
        let mut launch = Command::new(&manager);
        launch
            .args(launch_args(instance))
            .creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB);
        guarded_launch(
            &marker,
            instance,
            launch,
            Duration::from_secs(30),
            &stopping,
            |remaining| {
                Ok(!needs_launch(
                    instance,
                    &startup_instances(&root, remaining)?,
                )?)
            },
        )
    })?;
    if stopping() {
        return Ok(());
    }
    let all = startup_instances(&root, Duration::from_secs(10))?;
    let mut checked = BTreeSet::new();
    for name in bound_names(config) {
        match bound_instance(name, &all) {
            Ok(instance) if checked.insert(instance.index) => {
                if let Err(error) = NativeSessions.check(&root, instance.index) {
                    errors.push(format!("{}: {error}", instance.name));
                }
            }
            Ok(_) => {}
            Err(error) => {
                let message = error.to_string();
                if !errors.contains(&message) {
                    errors.push(message);
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(invalid(errors.join("; ")))
    }
}

fn request_bound_instances(
    config: &planner_core::config::Config,
    all: &[Instance],
    stopping: impl Fn() -> bool,
    mut launch: impl FnMut(&Instance) -> Result<()>,
) -> Result<Vec<String>> {
    let mut used = BTreeSet::new();
    let mut errors = Vec::new();
    for name in bound_names(config) {
        if stopping() {
            break;
        }
        match bound_instance(name, all).and_then(|instance| {
            if used.insert(instance.index) && !instance.running {
                launch(instance)?;
            }
            Ok(())
        }) {
            Ok(()) => (),
            Err(error @ Error::Unsettled(_)) => return Err(error),
            Err(error) => errors.push(error.to_string()),
        }
    }
    Ok(errors)
}

fn bound_names(config: &planner_core::config::Config) -> impl Iterator<Item = &str> {
    config
        .profiles
        .iter()
        .filter(|profile| profile.enabled)
        .flat_map(|profile| config.devices_for(profile))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_timeout_keeps_a_pending_marker_until_reconciled() {
        // The child simulates a manager that stays alive after the caller's deadline.
        const GATE: &str = "PLANNER_TEST_MANAGER_GATE";
        if let Some(gate) = std::env::var_os(GATE) {
            let gate = PathBuf::from(gate);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !gate.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("pending.json");
        let gate = dir.path().join("release");
        let instance = Instance {
            index: 1,
            name: "fixture".into(),
            running: false,
        };
        let child = || {
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "service::mumu::tests::launch_timeout_keeps_a_pending_marker_until_reconciled",
                ])
                .env(GATE, &gate);
            command
        };
        assert!(matches!(
            guarded_launch(
                &marker,
                &instance,
                child(),
                Duration::from_millis(150),
                &|| false,
                |_| Ok(true)
            ),
            Err(Error::Unsettled(_))
        ));
        assert!(require_settled_startup(&marker).is_err());
        std::fs::write(&gate, b"").unwrap();
        std::fs::remove_file(&marker).unwrap();
        guarded_launch(
            &marker,
            &instance,
            child(),
            Duration::from_secs(5),
            &|| false,
            |_| Ok(true),
        )
        .unwrap();
        require_settled_startup(&marker).unwrap();
    }

    #[test]
    fn startup_attempts_each_stopped_enabled_binding_even_if_another_binding_is_missing() {
        let directory = tempfile::tempdir().unwrap();
        let accounts = [
            ("STRASSE", true),
            ("missing", true),
            ("running", true),
            ("disabled", false),
            ("last", true),
        ]
        .into_iter()
        .map(|(name, enabled)| {
            (
                name.to_owned(),
                format!("name='{name}'\nenabled={enabled}\n"),
            )
        })
        .collect();
        let docs = planner_core::config::workspace::Documents {
            daemon: planner_core::config::workspace::DEFAULT_CONFIG.into(),
            accounts,
        };
        let snapshot = planner_core::config::Snapshot::from_documents(
            &docs,
            &directory.path().join("config.toml"),
        )
        .unwrap();
        let instances = ["Straße", "running", "disabled", "last", "unbound"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| Instance {
                index: index as u32,
                name: name.into(),
                running: name == "running",
            })
            .collect::<Vec<_>>();
        let mut opened = Vec::new();
        let errors = request_bound_instances(
            &snapshot.config,
            &instances,
            || false,
            |instance| {
                opened.push(instance.index);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(opened, [0, 3]);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("missing"));
    }
}
