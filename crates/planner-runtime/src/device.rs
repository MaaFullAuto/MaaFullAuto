//! Emulator-agnostic device transport and read-only provider boundary.
//!
//! Every device backend guarantees three invariants:
//! 1. A stable canonical identity (`device_key` / `same_device`) for scheduling mutual exclusion.
//! 2. Read-only readiness probing returning an ADB executable and address without starting/stopping emulators.
//! 3. A `CoreTransport` describing how MaaCore connects; emulator-internal details such as MuMu 12
//!    enhanced screenshot/touch live inside the transport variant itself rather than leaking outward.
use crate::{
    Error, Result,
    cancellation::Cancellation,
    mumu::name_key,
    process::{ProcessRunner, invocation},
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Describes how MaaCore connects to a target Android device/emulator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CoreTransport {
    /// MuMu 12 emulator: configures `MuMuEmulator12` enhanced mode internally on Windows
    /// and verifies local host session ownership before connecting.
    MuMu12 { root: PathBuf, index: u32 },
    /// Standard ADB transport for any MaaCore-supported emulator, container, or device.
    /// `config` matches a preset name in MaaCore's `resource/config.json` (e.g. `"General"`).
    Adb { config: String },
}

impl CoreTransport {
    pub fn mumu12(root: impl Into<PathBuf>, index: u32) -> Self {
        Self::MuMu12 {
            root: root.into(),
            index,
        }
    }

    pub fn adb(config: impl Into<String>) -> Self {
        Self::Adb {
            config: config.into(),
        }
    }

    pub fn adb_general() -> Self {
        Self::adb("General")
    }

    /// MaaCore `AsstConnect` preset name (`resource/config.json`).
    pub fn core_config_name(&self) -> &str {
        match self {
            Self::MuMu12 { .. } => "MuMuEmulator12",
            Self::Adb { config } => config.as_str(),
        }
    }

    /// Optional MaaCore `AsstSetConnectionExtras(key, json)` payload for enhanced transports.
    /// Emulator-internal connection details (such as MuMu 12 renderer extras) stay encapsulated here.
    pub fn core_connection_extras(
        &self,
        client_type: &str,
        enhanced_touch: bool,
    ) -> Result<Option<(&'static str, String)>> {
        match self {
            Self::MuMu12 { root, index } if cfg!(windows) => {
                let mumu_path = root
                    .to_str()
                    .ok_or_else(|| Error::Invalid("non-UTF8 MuMu path".into()))?;
                // MuMu's renderer SDK accepts DOS drive paths but rejects verbatim drive paths.
                #[cfg(windows)]
                let mumu_path = if matches!(root.components().next(),
                    Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::VerbatimDisk(_)))
                {
                    mumu_path.strip_prefix(r"\\?\").unwrap_or(mumu_path)
                } else {
                    mumu_path
                };
                let extras = serde_json::json!({
                    "path": mumu_path,
                    "index": index,
                    "touch": enhanced_touch,
                    "client_type": client_type,
                });
                Ok(Some(("MuMuEmulator12", serde_json::to_string(&extras)?)))
            }
            Self::MuMu12 { .. } | Self::Adb { .. } => Ok(None),
        }
    }

    /// Whether MaaCore must confirm enhanced screenshot activation before executing tasks.
    pub fn requires_enhanced_screenshot(&self) -> bool {
        matches!(self, Self::MuMu12 { .. })
    }

    /// Verifies host session ownership when required by this transport.
    pub fn verify_session(&self, sessions: &dyn crate::mumu::SessionProbe) -> Result<()> {
        if let Self::MuMu12 { root, index } = self {
            sessions.check(root, *index)?;
        }
        Ok(())
    }

    /// Returns `(root, index)` when this transport uses a local MuMu 12 installation.
    pub fn mumu_session(&self) -> Option<(&Path, u32)> {
        match self {
            Self::MuMu12 { root, index } => Some((root.as_path(), *index)),
            Self::Adb { .. } => None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::MuMu12 { root, .. } => {
                if !root.is_absolute() {
                    return Err(Error::Invalid("worker paths must be absolute".into()));
                }
                Ok(())
            }
            Self::Adb { config } => {
                if config.trim().is_empty() {
                    return Err(Error::Invalid(
                        "ADB transport requires a non-empty MaaCore config preset".into(),
                    ));
                }
                Ok(())
            }
        }
    }

    /// Canonical exclusion key identifying the underlying device.
    pub fn device_key(&self, address: &str) -> String {
        match self {
            Self::MuMu12 { root, index } => {
                let canonical = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
                let norm = canonical.to_string_lossy().to_lowercase();
                format!("mumu12:{norm}:{index}")
            }
            Self::Adb { .. } => format!("adb:{}", address.trim().to_lowercase()),
        }
    }

    /// Compares whether two transports target the exact same underlying device.
    pub fn same_device(&self, my_address: &str, other: &Self, other_address: &str) -> bool {
        match (self, other) {
            (
                Self::MuMu12 { root, index },
                Self::MuMu12 {
                    root: other_root,
                    index: other_index,
                },
            ) => index == other_index && same_path(root, other_root),
            (Self::Adb { .. }, Self::Adb { .. }) => {
                my_address.trim().eq_ignore_ascii_case(other_address.trim())
            }
            _ => false,
        }
    }
}

/// Read-only observation of a discovered or configured device instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInstance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    pub name: String,
    pub running: bool,
    pub adb: PathBuf,
    pub address: Option<String>,
    pub transport: CoreTransport,
}

impl DeviceInstance {
    pub fn device_key(&self) -> String {
        self.transport
            .device_key(self.address.as_deref().unwrap_or(&self.name))
    }
}

/// A verified, Android-ready device endpoint ready for MaaCore connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadyDevice {
    pub name: String,
    pub adb: PathBuf,
    pub address: String,
    pub transport: CoreTransport,
}

impl ReadyDevice {
    pub fn device_key(&self) -> String {
        self.transport.device_key(&self.address)
    }
}

/// Common read-only discovery, readiness, and optional emulator control boundary.
///
/// Implementations must never implicitly launch or terminate emulators during discovery or readiness.
pub trait DeviceProvider: Send + Sync {
    fn kind(&self) -> &'static str;
    fn list_instances(&self) -> Result<Vec<DeviceInstance>>;
    fn wait_ready(
        &self,
        name: &str,
        cancel: &Cancellation,
        timeout: Duration,
        poll: Duration,
    ) -> Result<ReadyDevice>;

    /// Verifies host session ownership for local emulator transports when applicable.
    fn verify_session(&self, _transport: &CoreTransport) -> Result<()> {
        Ok(())
    }

    /// Optional emulator launch action (used only at daemon startup, never during schedules).
    /// Returns `Ok(false)` when unsupported by this provider.
    fn launch(&self, _instance: &DeviceInstance) -> Result<bool> {
        Ok(false)
    }

    /// Optional emulator window show/hide action. Returns `Ok(false)` when unsupported.
    fn set_window_visible(&self, _instance: &DeviceInstance, _visible: bool) -> Result<bool> {
        Ok(false)
    }
}

/// Static configuration of a generic ADB device endpoint (for non-MuMu emulators or containers).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticAdbEndpoint {
    pub name: String,
    pub adb: PathBuf,
    pub address: String,
    pub config: String,
}

/// Reference `DeviceProvider` for generic ADB devices (LDPlayer, BlueStacks, Redroid, Waydroid, etc.).
pub struct StaticAdbProvider<R> {
    endpoints: Vec<StaticAdbEndpoint>,
    runner: R,
}

impl<R: ProcessRunner> StaticAdbProvider<R> {
    pub fn new(endpoints: Vec<StaticAdbEndpoint>, runner: R) -> Self {
        Self { endpoints, runner }
    }

    fn find_endpoint(&self, name: &str) -> Result<&StaticAdbEndpoint> {
        let key = name_key(name);
        let matches: Vec<_> = self
            .endpoints
            .iter()
            .filter(|e| name_key(&e.name) == key)
            .collect();
        match matches.as_slice() {
            [endpoint] => Ok(endpoint),
            [] => Err(Error::Runtime(format!("ADB device '{name}' not found"))),
            _ => Err(Error::Invalid(format!(
                "ambiguous ADB device name '{name}'"
            ))),
        }
    }

    fn probe_boot_completed(&self, endpoint: &StaticAdbEndpoint) -> bool {
        let connect = self.runner.run(&invocation(
            &endpoint.adb,
            &["connect", &endpoint.address],
            Duration::from_secs(10),
        ));
        if connect.is_err() {
            return false;
        }
        self.runner
            .run(&invocation(
                &endpoint.adb,
                &[
                    "-s",
                    &endpoint.address,
                    "shell",
                    "getprop",
                    "sys.boot_completed",
                ],
                Duration::from_secs(10),
            ))
            .is_ok_and(|o| o.stdout.trim_ascii() == b"1")
    }
}

impl<R: ProcessRunner> DeviceProvider for StaticAdbProvider<R> {
    fn kind(&self) -> &'static str {
        "adb"
    }

    fn list_instances(&self) -> Result<Vec<DeviceInstance>> {
        Ok(self
            .endpoints
            .iter()
            .map(|endpoint| DeviceInstance {
                index: None,
                name: endpoint.name.clone(),
                running: self.probe_boot_completed(endpoint),
                adb: endpoint.adb.clone(),
                address: Some(endpoint.address.clone()),
                transport: CoreTransport::adb(endpoint.config.clone()),
            })
            .collect())
    }

    fn wait_ready(
        &self,
        name: &str,
        cancel: &Cancellation,
        timeout: Duration,
        poll: Duration,
    ) -> Result<ReadyDevice> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let endpoint = self.find_endpoint(name)?;
        let start = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if self.probe_boot_completed(endpoint) {
                return Ok(ReadyDevice {
                    name: endpoint.name.clone(),
                    adb: endpoint.adb.clone(),
                    address: endpoint.address.clone(),
                    transport: CoreTransport::adb(endpoint.config.clone()),
                });
            }
            if start.elapsed() >= timeout {
                return Err(Error::Runtime(format!(
                    "ADB device '{}' readiness timed out",
                    endpoint.name
                )));
            }
            if cancel.wait(poll.min(timeout.saturating_sub(start.elapsed()))) {
                return Err(Error::Cancelled);
            }
        }
    }
}

pub fn same_path(root: &Path, other: &Path) -> bool {
    match (fs::canonicalize(root), fs::canonicalize(other)) {
        (Ok(a), Ok(b)) => a == b,
        _ => root == other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{Invocation, Output};

    struct FakeAdb {
        ready: bool,
    }
    impl ProcessRunner for FakeAdb {
        fn run(&self, call: &Invocation) -> Result<Output> {
            let args: Vec<_> = call
                .args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let stdout = match args.first().map(String::as_str) {
                Some("connect") => b"connected".to_vec(),
                Some("-s") if self.ready => b"1\n".to_vec(),
                _ => b"0\n".to_vec(),
            };
            Ok(Output {
                stdout,
                stderr: vec![],
            })
        }
    }

    #[test]
    fn core_transport_identity_and_serialization_cover_mumu_and_adb() {
        let mumu = CoreTransport::mumu12("/opt/mumu", 2);
        let adb = CoreTransport::adb("General");
        assert_eq!(mumu.core_config_name(), "MuMuEmulator12");
        assert_eq!(adb.core_config_name(), "General");
        assert_eq!(mumu.mumu_session(), Some((Path::new("/opt/mumu"), 2)));
        assert_eq!(adb.mumu_session(), None);
        assert!(mumu.same_device("127.0.0.1:16448", &mumu, "127.0.0.1:16448"));
        assert!(!mumu.same_device("127.0.0.1:16448", &adb, "127.0.0.1:16448"));
        assert!(adb.same_device("127.0.0.1:5555", &adb, "127.0.0.1:5555"));
        assert!(!adb.same_device("127.0.0.1:5555", &adb, "127.0.0.1:5557"));

        let roundtrip: CoreTransport =
            serde_json::from_str(&serde_json::to_string(&adb).unwrap()).unwrap();
        assert_eq!(roundtrip, adb);
    }

    #[test]
    fn static_adb_provider_resolves_ready_device_and_ignores_window_visibility() {
        let provider = StaticAdbProvider::new(
            vec![StaticAdbEndpoint {
                name: "redroid-1".into(),
                adb: PathBuf::from("/usr/bin/adb"),
                address: "127.0.0.1:5555".into(),
                config: "General".into(),
            }],
            FakeAdb { ready: true },
        );
        assert_eq!(provider.kind(), "adb");
        let instances = provider.list_instances().unwrap();
        assert_eq!(instances.len(), 1);
        assert!(instances[0].running);
        assert!(!provider.set_window_visible(&instances[0], false).unwrap());

        let ready = provider
            .wait_ready(
                "REDROID-1",
                &Cancellation::new(),
                Duration::from_secs(1),
                Duration::from_millis(10),
            )
            .unwrap();
        assert_eq!(ready.address, "127.0.0.1:5555");
        assert_eq!(ready.transport, CoreTransport::adb_general());
        assert_eq!(ready.device_key(), "adb:127.0.0.1:5555");
    }
}
