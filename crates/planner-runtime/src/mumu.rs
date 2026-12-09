//! MuMu discovery, window visibility and native session admission. No emulator lifecycle commands exist here.
use crate::cancellation::Cancellation;
use crate::{
    Error, Result,
    process::{ProcessRunner, invocation},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::ParseIntError,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use unicode_casefold::UnicodeCaseFold;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instance {
    pub index: u32,
    pub name: String,
    pub running: bool,
    pub address: Option<String>,
}
#[derive(Deserialize)]
struct Info {
    name: String,
    #[serde(default)]
    is_process_started: bool,
    adb_host_ip: Option<String>,
    adb_port: Option<serde_json::Value>,
    #[serde(default)]
    error_code: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceSummary {
    pub index: u32,
    pub name: String,
    pub running: bool,
}

fn parse_instance_rows<Row: DeserializeOwned, Output>(
    bytes: &[u8],
    mut parse: impl FnMut(std::result::Result<u32, ParseIntError>, Row) -> Result<Output>,
) -> Result<Vec<Output>> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let raw: BTreeMap<String, Row> = serde_json::from_slice(bytes)?;
    raw.into_iter()
        .map(|(index, row)| parse(index.parse(), row))
        .collect()
}

pub fn parse_instances(bytes: &[u8]) -> Result<Vec<Instance>> {
    let mut seen = BTreeSet::new();
    parse_instance_rows(bytes, |index, info: Info| {
        let index = index.map_err(|_| Error::Invalid("invalid MuMu instance index".into()))?;
        if !seen.insert(index) || info.name.trim().is_empty() || info.error_code != 0 {
            return Err(Error::Runtime(format!(
                "MuMu instance {index} unavailable or ambiguous"
            )));
        }
        let address = match (info.adb_host_ip, info.adb_port) {
            (Some(host), Some(port)) => {
                let port = port
                    .as_u64()
                    .or_else(|| port.as_str().and_then(|text| text.parse().ok()))
                    .filter(|port| *port <= 65535)
                    .ok_or_else(|| Error::Invalid("invalid MuMu ADB port".into()))?;
                if host.is_empty() || port == 0 {
                    None
                } else {
                    if host.parse::<std::net::Ipv4Addr>().is_err() {
                        return Err(Error::Invalid("invalid MuMu ADB host".into()));
                    }
                    Some(format!("{host}:{port}"))
                }
            }
            (None, None) => None,
            _ => return Err(Error::Invalid("incomplete MuMu ADB address".into())),
        };
        Ok(Instance {
            index,
            name: info.name,
            running: info.is_process_started,
            address,
        })
    })
}

/// Parse service startup and handoff metadata. Running state must be a boolean.
/// ADB fields are ignored. Names are kept verbatim and numeric index aliases remain separate rows.
pub fn parse_instance_summaries(bytes: &[u8]) -> Result<Vec<InstanceSummary>> {
    parse_instance_rows(bytes, |index, row: serde_json::Value| {
        if row
            .get("error_code")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
            != 0
        {
            return Err(Error::Invalid(
                "MuMu info reported an instance error".into(),
            ));
        }
        Ok(InstanceSummary {
            index: index.map_err(|_| Error::Invalid("invalid MuMu index".into()))?,
            name: row
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| Error::Invalid("missing MuMu name".into()))?
                .into(),
            running: row
                .get("is_process_started")
                .and_then(serde_json::Value::as_bool)
                .ok_or_else(|| Error::Invalid("missing MuMu running state".into()))?,
        })
    })
}
pub fn match_profiles(
    profiles: &[(String, String)],
    instances: &[Instance],
) -> Result<BTreeMap<String, Instance>> {
    let matches = match_profile_instances(profiles, instances);
    profiles
        .iter()
        .zip(matches)
        .map(|((profile, _), instance)| {
            let instance = instance.ok_or_else(|| {
                Error::Invalid(format!(
                    "{profile}: MuMu name must match one unique, unshared instance"
                ))
            })?;
            Ok((profile.clone(), instance.clone()))
        })
        .collect()
}
pub(crate) fn match_profile_instances<'a>(
    profiles: &[(String, String)],
    instances: &'a [Instance],
) -> Vec<Option<&'a Instance>> {
    let mut names = BTreeMap::new();
    for instance in instances {
        names
            .entry(name_key(&instance.name))
            .and_modify(|value| *value = None)
            .or_insert(Some(instance));
    }
    let mut profile_count = BTreeMap::new();
    let mut target_count = BTreeMap::new();
    let matches: Vec<_> = profiles
        .iter()
        .map(|(profile, name)| {
            *profile_count.entry(profile).or_insert(0) += 1;
            let instance = names.get(&name_key(name)).copied().flatten()?;
            *target_count.entry(instance.index).or_insert(0) += 1;
            Some(instance)
        })
        .collect();
    profiles
        .iter()
        .zip(matches)
        .map(|((profile, _), instance)| {
            instance.filter(|instance| {
                profile_count[profile] == 1 && target_count[&instance.index] == 1
            })
        })
        .collect()
}
pub trait SessionProbe: Send + Sync {
    fn check(&self, root: &Path, index: u32) -> Result<()>;
}
#[cfg(any(windows, test))]
fn device_index(args: &[std::ffi::OsString]) -> Result<Option<u32>> {
    use std::ffi::OsStr;

    fn decimal(value: &str) -> Option<u32> {
        if value.is_empty()
            || (value.len() > 1 && value.starts_with('0'))
            || !value.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        value.parse().ok()
    }
    fn vm_index(value: &str) -> Option<u32> {
        let versioned = value.strip_prefix("MuMuPlayer-")?;
        let (version, index) = versioned.rsplit_once('-')?;
        let (major, minor) = version.split_once('.')?;
        if !major.bytes().all(|byte| byte.is_ascii_digit())
            || !minor.bytes().all(|byte| byte.is_ascii_digit())
            || major.is_empty()
            || minor.is_empty()
            || major.contains('.')
            || minor.contains('.')
        {
            return None;
        }
        decimal(index)
    }

    let mut legacy = None;
    let mut vm = None;
    let mut position = 0;
    while position < args.len() {
        let arg = args[position].as_os_str();
        if arg == OsStr::new("-v") {
            if legacy.is_some() {
                return Err(Error::Invalid(
                    "duplicate MuMu device instance index".into(),
                ));
            }
            legacy = Some(
                args.get(position + 1)
                    .and_then(|value| value.to_str())
                    .and_then(decimal)
                    .ok_or_else(|| Error::Invalid("malformed MuMu device index".into()))?,
            );
            position += 2;
        } else if arg == OsStr::new("--vm") {
            if vm.is_some() {
                return Err(Error::Invalid("duplicate MuMu device VM name".into()));
            }
            vm = Some(
                args.get(position + 1)
                    .and_then(|value| value.to_str())
                    .and_then(vm_index)
                    .ok_or_else(|| Error::Invalid("malformed MuMu device VM name".into()))?,
            );
            position += 2;
        } else if arg
            .to_str()
            .is_some_and(|value| value.starts_with("-v=") || value.starts_with("--vm="))
        {
            return Err(Error::Invalid("malformed MuMu device arguments".into()));
        } else {
            position += 1;
        }
    }
    match (legacy, vm) {
        (Some(legacy), Some(vm)) if legacy != vm => Err(Error::Invalid(
            "conflicting MuMu device instance indices".into(),
        )),
        (legacy, vm) => Ok(legacy.or(vm)),
    }
}
#[cfg(any(windows, test))]
fn observe_session(mut probe: impl FnMut() -> Result<()>) -> Result<()> {
    // A snapshot can contain a process that exited before its metadata was read.
    // Accept only a new, complete observation and never retry a definite mismatch.
    for _ in 0..2 {
        match probe() {
            Err(Error::MuMuIdentityUnavailable { .. }) => {
                std::thread::sleep(Duration::from_millis(50));
            }
            result => return result,
        }
    }
    probe()
}

#[cfg(any(windows, test))]
fn device_candidate(
    root: &Path,
    index: u32,
    path: Option<&Path>,
    args: &[std::ffi::OsString],
    same_owner: impl FnOnce() -> Result<bool>,
    unavailable: impl Fn(&'static str) -> Error,
) -> Result<bool> {
    if path.is_some_and(|path| !path.starts_with(root)) {
        return Ok(false);
    }
    let observed_index = device_index(args);
    if matches!(observed_index, Ok(Some(other)) if other != index) || !same_owner()? {
        return Ok(false);
    }
    if path.is_none() {
        return Err(unavailable("executable path"));
    }
    if args.is_empty() {
        return Err(unavailable("instance command line"));
    }
    Ok(observed_index? == Some(index))
}

pub struct NativeSessions;
impl SessionProbe for NativeSessions {
    fn check(&self, root: &Path, index: u32) -> Result<()> {
        crate::require_windows()?;
        #[cfg(windows)]
        {
            let root = std::fs::canonicalize(root)?;
            observe_session(|| Self::inspect(&root, index))
        }
        #[cfg(not(windows))]
        {
            let _ = (root, index);
            unreachable!()
        }
    }
}
#[cfg(windows)]
impl NativeSessions {
    fn inspect(root: &Path, index: u32) -> Result<()> {
        use sysinfo::{Pid, ProcessRefreshKind, RefreshKind, System, UpdateKind};
        fn session(pid: u32) -> Option<u32> {
            let mut session = 0;
            let ok = unsafe {
                windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId(pid, &mut session)
            };
            (ok != 0).then_some(session)
        }
        let refresh = ProcessRefreshKind::nothing()
            .with_user(UpdateKind::Always)
            .with_exe(UpdateKind::Always)
            .with_cmd(UpdateKind::Always);
        let system = System::new_with_specifics(RefreshKind::nothing().with_processes(refresh));
        let current = std::process::id();
        let current_identity = |field| Error::MuMuIdentityUnavailable {
            process: "current process",
            pid: current,
            field,
        };
        let current_session =
            session(current).ok_or_else(|| current_identity("Windows session"))?;
        let user = system
            .process(Pid::from_u32(current))
            .and_then(|p| p.user_id())
            .ok_or_else(|| current_identity("Windows owner"))?;
        let mut devices = Vec::new();
        for (pid, process) in system.processes() {
            let name = process.name();
            let (component, is_device) = if name.eq_ignore_ascii_case("MuMuNxDevice.exe") {
                ("MuMuNxDevice.exe", true)
            } else if name.eq_ignore_ascii_case("MuMuVMMHeadless.exe") {
                ("MuMuVMMHeadless.exe", false)
            } else {
                continue;
            };
            let pid = pid.as_u32();
            let unavailable = |field| Error::MuMuIdentityUnavailable {
                process: component,
                pid,
                field,
            };
            let same_owner = || {
                process
                    .user_id()
                    .map(|owner| owner == user)
                    .ok_or_else(|| unavailable("Windows owner"))
            };
            let windows_session = || session(pid).ok_or_else(|| unavailable("Windows session"));
            if is_device {
                let path = process.exe().and_then(|path| path.canonicalize().ok());
                if device_candidate(
                    root,
                    index,
                    path.as_deref(),
                    process.cmd(),
                    same_owner,
                    unavailable,
                )? {
                    devices.push(windows_session()?);
                }
            } else if windows_session()? != current_session && same_owner()? {
                return Err(Error::Runtime(
                    "MuMu engine belongs to another Windows session".into(),
                ));
            }
        }
        if devices != [current_session] {
            return Err(Error::Runtime(
                "MuMu device does not uniquely belong to this Windows session".into(),
            ));
        }
        Ok(())
    }
}
pub struct MuMu<R, S> {
    pub root: PathBuf,
    pub runner: R,
    pub sessions: S,
}
impl<R: ProcessRunner, S: SessionProbe> MuMu<R, S> {
    pub fn discover(root: PathBuf, runner: R, sessions: S) -> Result<Self> {
        for name in ["MuMuManager.exe", "adb.exe"] {
            if !root.join("nx_main").join(name).is_file() {
                return Err(Error::Invalid(format!("missing MuMu executable {name}")));
            }
        }
        Ok(Self {
            root,
            runner,
            sessions,
        })
    }
    fn manager_info(&self) -> Result<Vec<u8>> {
        Ok(self
            .runner
            .run(&invocation(
                &self.root.join("nx_main/MuMuManager.exe"),
                &["info", "-v", "all"],
                Duration::from_secs(60),
            ))?
            .stdout)
    }
    pub fn instances(&self) -> Result<Vec<Instance>> {
        parse_instances(&self.manager_info()?)
    }
    /// Change only an existing, running instance in this user's Windows session.
    pub fn set_window_visible(&self, instance: &Instance, visible: bool) -> Result<()> {
        let current = self.current(instance)?;
        if !current.running {
            return Err(Error::NotRunning(instance.index));
        }
        self.sessions.check(&self.root, instance.index)?;
        let output = self.runner.run(&invocation(
            &self.root.join("nx_main/MuMuManager.exe"),
            &[
                "control",
                "-v",
                &instance.index.to_string(),
                if visible {
                    "show_window"
                } else {
                    "hide_window"
                },
            ],
            Duration::from_secs(5),
        ))?;
        #[derive(Deserialize)]
        struct Reply {
            errcode: i64,
        }
        let reply: Reply = serde_json::from_slice(
            output
                .stdout
                .strip_prefix(&[0xef, 0xbb, 0xbf])
                .unwrap_or(&output.stdout),
        )?;
        if reply.errcode != 0 {
            return Err(Error::Runtime("MuMu window command rejected".into()));
        }
        Ok(())
    }
    fn current(&self, instance: &Instance) -> Result<Instance> {
        self.instances()?
            .into_iter()
            .find(|v| v.index == instance.index && v.name == instance.name)
            .ok_or_else(|| {
                Error::Runtime("MuMu instance disappeared or was renamed; rematch required".into())
            })
    }
    pub fn wait_ready(
        &self,
        instance: &Instance,
        cancel: &Cancellation,
        timeout: Duration,
        poll: Duration,
    ) -> Result<Instance> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let current = self.current(instance)?;
        if !current.running {
            return Err(Error::NotRunning(current.index));
        }
        let start = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let current = self.current(instance)?;
            if !current.running {
                return Err(Error::NotRunning(current.index));
            }
            self.sessions.check(&self.root, current.index)?;
            if let Some(address) = &current.address {
                self.runner.run(&invocation(
                    &self.root.join("nx_main/adb.exe"),
                    &["connect", address],
                    Duration::from_secs(10),
                ))?;
                let boot = self.runner.run(&invocation(
                    &self.root.join("nx_main/adb.exe"),
                    &["-s", address, "shell", "getprop", "sys.boot_completed"],
                    Duration::from_secs(10),
                ));
                if boot.is_ok_and(|o| o.stdout.trim_ascii() == b"1") {
                    self.sessions.check(&self.root, current.index)?;
                    return Ok(current);
                }
            }
            if start.elapsed() >= timeout {
                return Err(Error::Runtime(
                    "MuMu Android/ADB readiness timed out".into(),
                ));
            }
            if cancel.wait(poll.min(timeout.saturating_sub(start.elapsed()))) {
                return Err(Error::Cancelled);
            }
        }
    }
    pub fn check_session(&self, index: u32) -> Result<()> {
        self.sessions.check(&self.root, index)
    }

    pub fn adb_path(&self) -> PathBuf {
        self.root.join("nx_main/adb.exe")
    }

    pub fn to_device_instance(&self, instance: &Instance) -> crate::device::DeviceInstance {
        crate::device::DeviceInstance {
            index: Some(instance.index),
            name: instance.name.clone(),
            running: instance.running,
            adb: self.adb_path(),
            address: instance.address.clone(),
            transport: crate::device::CoreTransport::mumu12(&self.root, instance.index),
        }
    }
}

impl<R: ProcessRunner, S: SessionProbe> crate::device::DeviceProvider for MuMu<R, S> {
    fn kind(&self) -> &'static str {
        "mumu12"
    }

    fn list_instances(&self) -> Result<Vec<crate::device::DeviceInstance>> {
        Ok(self
            .instances()?
            .iter()
            .map(|instance| self.to_device_instance(instance))
            .collect())
    }

    fn wait_ready(
        &self,
        name: &str,
        cancel: &Cancellation,
        timeout: Duration,
        poll: Duration,
    ) -> Result<crate::device::ReadyDevice> {
        let key = name_key(name);
        let instances = self.instances()?;
        let matches: Vec<_> = instances
            .into_iter()
            .filter(|instance| name_key(&instance.name) == key)
            .collect();
        let target = match matches.as_slice() {
            [instance] => instance.clone(),
            [] => {
                return Err(Error::Runtime(format!("MuMu instance '{name}' not found")));
            }
            _ => {
                return Err(Error::Invalid(format!(
                    "ambiguous MuMu instance name '{name}'"
                )));
            }
        };
        let ready = MuMu::wait_ready(self, &target, cancel, timeout, poll)?;
        let address = ready
            .address
            .ok_or_else(|| Error::Runtime("MuMu ready instance missing ADB address".into()))?;
        Ok(crate::device::ReadyDevice {
            name: ready.name,
            adb: self.adb_path(),
            address,
            transport: crate::device::CoreTransport::mumu12(&self.root, ready.index),
        })
    }

    fn verify_session(&self, transport: &crate::device::CoreTransport) -> Result<()> {
        if let Some((root, index)) = transport.mumu_session() {
            self.sessions.check(root, index)?;
        }
        Ok(())
    }

    fn set_window_visible(
        &self,
        instance: &crate::device::DeviceInstance,
        visible: bool,
    ) -> Result<bool> {
        let Some((_root, index)) = instance.transport.mumu_session() else {
            return Ok(false);
        };
        let native = Instance {
            index,
            name: instance.name.clone(),
            running: instance.running,
            address: instance.address.clone(),
        };
        MuMu::set_window_visible(self, &native, visible)?;
        Ok(true)
    }
}
/// The same Unicode name identity used by Manager profile matching.
pub fn name_key(name: &str) -> String {
    name.case_fold().collect()
}

/// Validate a configured installation or read Windows installation metadata.
/// This never executes MuMu, starts an instance, or chooses an arbitrary installation.
pub fn locate_root(configured: Option<&Path>) -> Result<PathBuf> {
    crate::require_windows()?;
    if let Some(root) = configured {
        validate_root(root)?;
        return Ok(root.to_owned());
    }
    select_root(installation_candidates())
}
fn validate_root(root: &Path) -> Result<()> {
    if !root.is_absolute() {
        return Err(Error::Invalid("MuMu root must be absolute".into()));
    }
    for name in ["MuMuManager.exe", "adb.exe"] {
        let path = root.join("nx_main").join(name);
        if !path.is_file() {
            return Err(Error::Invalid(
                "MuMu installation executables are missing".into(),
            ));
        }
        crate::cache::reject_reparse(&path)?;
    }
    Ok(())
}
/// Fixture seam for installed metadata; duplicates resolving to the same installation are one candidate.
pub fn select_root(candidates: impl IntoIterator<Item = PathBuf>) -> Result<PathBuf> {
    let mut valid = BTreeMap::new();
    for candidate in candidates {
        if validate_root(&candidate).is_ok() {
            let root = std::fs::canonicalize(candidate)?;
            valid
                .entry(name_key(&root.to_string_lossy()))
                .or_insert(root);
        }
    }
    match valid.len() {
        1 => Ok(valid.into_values().next().unwrap()),
        0 => Err(Error::Invalid(
            "MuMu installation not found; configure mumu.path".into(),
        )),
        _ => Err(Error::Invalid(
            "multiple MuMu installations found; configure mumu.path".into(),
        )),
    }
}
#[cfg(not(windows))]
fn installation_candidates() -> Vec<PathBuf> {
    Vec::new()
}
#[cfg(windows)]
fn installation_candidates() -> Vec<PathBuf> {
    use crate::win_security::wide;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::{
        Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS},
        System::Registry::*,
    };
    struct Key(HKEY);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
    fn value(key: HKEY, child: &[u16], name: &str) -> Option<std::ffi::OsString> {
        let mut buffer = vec![0u16; 8192];
        let mut size = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                key,
                child.as_ptr(),
                wide(name).as_ptr(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                std::ptr::null_mut(),
                buffer.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != ERROR_SUCCESS || !size.is_multiple_of(2) || size as usize > buffer.len() * 2 {
            return None;
        }
        let length = (size as usize / 2).saturating_sub(1);
        Some(std::ffi::OsString::from_wide(&buffer[..length]))
    }
    let mut candidates = Vec::new();
    for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for view in [KEY_WOW64_32KEY, KEY_WOW64_64KEY] {
            let mut handle = std::ptr::null_mut();
            let status = unsafe {
                RegOpenKeyExW(
                    hive,
                    wide("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall").as_ptr(),
                    0,
                    KEY_READ | view,
                    &mut handle,
                )
            };
            if status != ERROR_SUCCESS {
                continue;
            }
            let key = Key(handle);
            for index in 0..5000 {
                let mut name = [0u16; 256];
                let mut length = name.len() as u32;
                let status = unsafe {
                    RegEnumKeyExW(
                        key.0,
                        index,
                        name.as_mut_ptr(),
                        &mut length,
                        std::ptr::null(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if status == ERROR_NO_MORE_ITEMS {
                    break;
                }
                if status != ERROR_SUCCESS || length as usize >= name.len() {
                    continue;
                }
                name[length as usize] = 0;
                let display = value(key.0, &name, "DisplayName")
                    .unwrap_or_else(|| std::ffi::OsString::from_wide(&name[..length as usize]));
                if !name_key(&display.to_string_lossy()).contains("mumu") {
                    continue;
                }
                if let Some(location) = value(key.0, &name, "InstallLocation") {
                    candidates.push(PathBuf::from(location));
                }
                for field in ["DisplayIcon", "UninstallString"] {
                    if let Some(location) = value(key.0, &name, field) {
                        let text = location.to_string_lossy();
                        let text = text.trim();
                        let executable = if let Some(quoted) = text.strip_prefix('"') {
                            quoted.split('"').next().unwrap_or("")
                        } else {
                            text.split(',').next().unwrap_or("")
                        };
                        if let Some(parent) = Path::new(executable).parent() {
                            candidates.push(parent.to_owned());
                            if let Some(root) = parent.parent() {
                                candidates.push(root.to_owned());
                            }
                        }
                    }
                }
            }
        }
    }
    for variable in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(variable) {
            for suffix in [
                "Netease/MuMuPlayer-12.0",
                "Netease/MuMuPlayerGlobal-12.0",
                "MuMuPlayer-12.0",
                "MuMuPlayerGlobal-12.0",
                "Netease/MuMuPlayer",
            ] {
                candidates.push(PathBuf::from(&base).join(suffix));
            }
        }
    }
    candidates
}
#[cfg(test)]
mod tests {
    use super::{
        Error, InstanceSummary, device_candidate, device_index, observe_session,
        parse_instance_summaries, parse_instances,
    };
    use std::{ffi::OsString, path::Path};

    #[test]
    fn manager_parsers_preserve_their_running_state_and_adb_requirements() {
        let mut response = b"\xef\xbb\xbf".to_vec();
        response.extend_from_slice(
            br#"{"7":{"name":"Device","adb_host_ip":"127.0.0.1","adb_port":"16416"}}"#,
        );
        let instances = parse_instances(&response).unwrap();
        assert!(!instances[0].running);
        assert_eq!(instances[0].address.as_deref(), Some("127.0.0.1:16416"));
        assert!(matches!(
            parse_instance_summaries(&response),
            Err(Error::Invalid(message)) if message == "missing MuMu running state"
        ));

        let mut response = b"\xef\xbb\xbf".to_vec();
        response.extend_from_slice(
            br#"{
                "2":{"name":"Other","is_process_started":false},
                "01":{"name":"","is_process_started":true,"adb_host_ip":42},
                "1":{"name":"Device","is_process_started":true,"error_code":"not a number"}
            }"#,
        );
        assert_eq!(
            parse_instance_summaries(&response).unwrap(),
            [
                InstanceSummary {
                    index: 1,
                    name: String::new(),
                    running: true
                },
                InstanceSummary {
                    index: 1,
                    name: "Device".into(),
                    running: true
                },
                InstanceSummary {
                    index: 2,
                    name: "Other".into(),
                    running: false
                },
            ]
        );
        assert!(matches!(parse_instances(&response), Err(Error::Json(_))));
    }

    #[test]
    fn manager_parsers_preserve_validation_order_and_error_messages() {
        let response = br#"{"invalid":{"name":"Device","error_code":1}}"#;
        assert!(matches!(
            parse_instances(response),
            Err(Error::Invalid(message)) if message == "invalid MuMu instance index"
        ));
        assert!(matches!(
            parse_instance_summaries(response),
            Err(Error::Invalid(message)) if message == "MuMu info reported an instance error"
        ));
        for response in [
            br#"{"1":{"name":" "}}"#.as_slice(),
            br#"{"01":{"name":"First"},"1":{"name":"Second"}}"#,
        ] {
            assert!(matches!(
                parse_instances(response),
                Err(Error::Runtime(message)) if message == "MuMu instance 1 unavailable or ambiguous"
            ));
        }
    }

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(|value| (*value).into()).collect()
    }

    fn unavailable(field: &'static str) -> Error {
        Error::MuMuIdentityUnavailable {
            process: "MuMuNxDevice.exe",
            pid: 1,
            field,
        }
    }

    #[test]
    fn unrelated_instances_do_not_require_readable_owners() {
        let root = Path::new("install");
        let target = root.join("MuMuNxDevice.exe");
        let other_install = Path::new("other/MuMuNxDevice.exe");
        let owner = || panic!("irrelevant process owner queried");
        for (path, argv) in [(&*target, args(&["-v", "1"])), (other_install, args(&[]))] {
            assert!(!device_candidate(root, 0, Some(path), &argv, owner, unavailable).unwrap());
        }
        let argv = args(&["-v", "0"]);
        assert!(matches!(
            device_candidate(
                root,
                0,
                Some(&target),
                &argv,
                || Err(unavailable("owner")),
                unavailable
            ),
            Err(Error::MuMuIdentityUnavailable { pid: 1, .. })
        ));
        assert!(device_candidate(root, 0, Some(&target), &argv, || Ok(true), unavailable).unwrap());
        assert!(
            !device_candidate(root, 0, Some(&target), &argv, || Ok(false), unavailable).unwrap()
        );
    }

    #[test]
    fn retries_incomplete_observations_with_a_strict_bound() {
        let mut calls = 0;
        observe_session(|| {
            calls += 1;
            if calls == 1 {
                return Err(unavailable("owner"));
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, 2);

        calls = 0;
        assert!(
            observe_session(|| {
                calls += 1;
                Err(unavailable("owner"))
            })
            .is_err()
        );
        assert_eq!(calls, 3);

        calls = 0;
        assert!(
            observe_session(|| {
                calls += 1;
                Err(Error::Runtime("another Windows session".into()))
            })
            .is_err()
        );
        assert_eq!(calls, 1);
    }

    #[test]
    fn parses_observed_device_argv() {
        assert_eq!(
            device_index(&args(&["MuMuNxDevice.exe", "--vm", "MuMuPlayer-12.0-0"])).unwrap(),
            Some(0)
        );
        assert_eq!(
            device_index(&args(&[
                "MuMuNxDevice.exe",
                "-v",
                "1",
                "--vm",
                "MuMuPlayer-12.0-1",
            ]))
            .unwrap(),
            Some(1)
        );
    }

    #[test]
    fn accepts_agreeing_legacy_and_vm_indices() {
        assert_eq!(
            device_index(&args(&["-v", "1", "--vm", "MuMuPlayer-12.0-1"])).unwrap(),
            Some(1)
        );
    }

    #[test]
    fn rejects_conflicting_or_duplicate_device_indices() {
        for argv in [
            &["-v", "0", "--vm", "MuMuPlayer-12.0-1"][..],
            &["--vm", "MuMuPlayer-12.0-0", "-v", "1"][..],
            &["-v", "1", "-v", "1"][..],
            &["--vm", "MuMuPlayer-12.0-1", "--vm", "MuMuPlayer-12.0-1"][..],
        ] {
            assert!(device_index(&args(argv)).is_err(), "{argv:?}");
        }
    }

    #[test]
    fn rejects_incomplete_or_malformed_device_arguments() {
        for argv in [
            &["-v"][..],
            &["--vm"][..],
            &["-v", "--vm", "MuMuPlayer-12.0-0"][..],
            &["-v", "1", "--vm"][..],
            &["-v=1"][..],
            &["--vm=MuMuPlayer-12.0-1"][..],
            &["-v", "+1"][..],
            &["-v", "-1"][..],
            &["-v", "01"][..],
            &["-v", "4294967296"][..],
            &["--vm", "MuMuPlayer-12.0"][..],
            &["--vm", "MuMuPlayer-12-1"][..],
            &["--vm", "MuMuPlayer-12.0-"][..],
            &["--vm", "MuMuPlayer-12.0--1"][..],
            &["--vm", "MuMuPlayer-12.0-01"][..],
            &["--vm", "MuMuPlayer-12.0-1-extra"][..],
            &["--vm", "MuMuPlayer-12.0-4294967296"][..],
        ] {
            assert!(device_index(&args(argv)).is_err(), "{argv:?}");
        }
    }
}
