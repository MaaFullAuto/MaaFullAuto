//! Official-client updates inspect real installed metadata. Never starts or closes an emulator.
use crate::cancellation::Cancellation;
use crate::{
    Error, Result,
    apk::{self, ApkInfo},
    game_delta::{self, APK_LIMIT},
    http::{Client, Request},
    mumu::{Instance, MuMu, SessionProbe},
    process::{ProcessRunner, invocation},
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
pub const PACKAGE: &str = "com.hypergryph.arknights";
pub const APK_HOST: &str = "ak.hycdn.cn";
pub const LATEST_URL: &str = "https://ak.hypergryph.com/downloads/android_lastest";
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatestApk {
    pub url: String,
    pub metadata: ApkInfo,
    pub checked_at: i64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Comparison {
    UpToDate,
    Ahead,
    UpdateRequired,
}
pub fn comparison(current: &ApkInfo, target: &ApkInfo) -> Result<Comparison> {
    if current.package != target.package {
        return Err(Error::Invalid("APK package mismatch".into()));
    }
    if current == target {
        return Ok(Comparison::UpToDate);
    }
    fn numbers(s: &str) -> Option<Vec<u64>> {
        s.split('.')
            .map(|s| {
                if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
                    s.parse().ok()
                } else {
                    None
                }
            })
            .collect()
    }
    if current.version_code > target.version_code
        || current.version_code == target.version_code
            && matches!((numbers(&current.version_name),numbers(&target.version_name)),(Some(a),Some(b)) if a>b)
    {
        return Ok(Comparison::Ahead);
    }
    Ok(Comparison::UpdateRequired)
}
pub fn installed_info(output: &str, package: &str) -> Result<ApkInfo> {
    let mut code = None;
    let mut name = None;
    for line in output.lines() {
        if let Some((_, after)) = line.split_once("versionCode=") {
            code = after
                .split_whitespace()
                .next()
                .and_then(|s| s.parse::<u64>().ok());
        }
        if let Some((_, after)) = line.split_once("versionName=") {
            name = Some(after.trim().to_owned());
        }
    }
    let version_name = name.filter(|s| !s.is_empty()).ok_or_else(|| {
        Error::Runtime("installed official-client metadata is unknown; refusing new install".into())
    })?;
    Ok(ApkInfo {
        package: package.into(),
        version_code: code
            .ok_or_else(|| Error::Runtime("installed versionCode is unknown".into()))?,
        version_name,
    })
}
pub fn latest_apk(client: &dyn Client, cancel: &Cancellation, now: i64) -> Result<LatestApk> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let mut request = Request::get(LATEST_URL, 0);
    request.headers_only = true;
    let response = client.send(&request)?;
    if !(200..300).contains(&response.status) {
        return Err(Error::Runtime("official latest APK endpoint failed".into()));
    }
    apk::validate_url(&response.url, APK_HOST)?;
    let metadata = apk::read_remote_apk(client, &response.url, APK_HOST, cancel)?;
    if metadata.package != PACKAGE {
        return Err(Error::Invalid(
            "latest download is not official Arknights package".into(),
        ));
    }
    Ok(LatestApk {
        url: response.url,
        metadata,
        checked_at: now,
    })
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitStatus {
    UpToDate,
    Ahead,
    UpdateRequired,
    UpdatedResourcesPending,
    /// An APK installation was invoked but its Android outcome is unconfirmed.
    RecoveryRequired,
    NotRunning,
    Unavailable,
    Cancelled,
    Error,
}
impl From<Comparison> for UnitStatus {
    fn from(c: Comparison) -> Self {
        match c {
            Comparison::UpToDate => Self::UpToDate,
            Comparison::Ahead => Self::Ahead,
            Comparison::UpdateRequired => Self::UpdateRequired,
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnitReport {
    pub profile: String,
    pub index: Option<u32>,
    pub status: UnitStatus,
    pub current: Option<ApkInfo>,
    pub reason: Option<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateReport {
    pub latest: LatestApk,
    pub units: Vec<UnitReport>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallNotice {
    #[serde(default)]
    pub instance: Option<Instance>,
    pub profile: String,
    pub instance_index: u32,
    pub target: ApkInfo,
}
pub(crate) struct CancelWriter<'a> {
    pub file: &'a mut File,
    pub cancel: &'a Cancellation,
}
impl Write for CancelWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(std::io::Error::other("APK download cancelled"));
        }
        self.file.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateExclusions {
    pub profiles: BTreeSet<String>,
    pub indices: BTreeSet<u32>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePlan {
    pub profiles: Vec<(String, String)>,
    pub install: bool,
    #[serde(default)]
    pub exclusions: UpdateExclusions,
    pub cache_directory: PathBuf,
}
struct Artifact<'a> {
    client: &'a dyn Client,
    latest: &'a LatestApk,
    cache: &'a Path,
    downloaded: Option<DownloadedApk>,
    failed: bool,
    cancel: &'a Cancellation,
}
struct DownloadedApk {
    path: PathBuf,
    _directory: tempfile::TempDir,
    _cleanup_guard: File,
}
impl DownloadedApk {
    fn create(cache: &Path) -> Result<Self> {
        fs::create_dir_all(cache)?;
        crate::cache::reject_reparse(cache)?;
        let lock_path = cache.join(".artifact.lock");
        if lock_path.exists() {
            crate::cache::reject_reparse(&lock_path)?;
        }
        let guard = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)?;
        // Cleanup takes the exclusive side while removing stale APK directories.
        FileExt::try_lock_shared(&guard)?;
        let temporary = tempfile::Builder::new().prefix(".apk-").tempdir_in(cache)?;
        Ok(Self {
            path: temporary.path().join("latest.apk"),
            _directory: temporary,
            _cleanup_guard: guard,
        })
    }
}
impl Artifact<'_> {
    fn get(&mut self, prepare_delta: impl FnOnce(&Path, &Path) -> Result<bool>) -> Result<&Path> {
        if self.failed {
            return Err(Error::Runtime(
                "APK download already failed in this operation; not downloading again".into(),
            ));
        }
        if self.downloaded.is_none() {
            self.failed = true;
            apk::validate_url(&self.latest.url, APK_HOST)?;
            game_delta::check_cancel(self.cancel)?;
            let staged = DownloadedApk::create(self.cache)?;
            let delta = prepare_delta(staged._directory.path(), &staged.path);
            game_delta::check_cancel(self.cancel)?;
            if matches!(delta, Err(Error::Cancelled)) {
                return Err(Error::Cancelled);
            }
            if !matches!(delta, Ok(true)) {
                self.download_full(&staged)?;
            }
            self.downloaded = Some(staged);
            self.failed = false;
        }
        Ok(&self.downloaded.as_ref().unwrap().path)
    }

    fn download_full(&self, staged: &DownloadedApk) -> Result<()> {
        let temporary = &staged._directory;
        let mut probe = Request::get(&self.latest.url, 0);
        probe.headers_only = true;
        probe.exact_url = true;
        probe.required_status = Some(200);
        let response = self.client.send(&probe)?;
        let expected = response
            .header("Content-Length")
            .map(|s| {
                s.parse::<u64>()
                    .map_err(|_| Error::Invalid("invalid APK content length".into()))
            })
            .transpose()?;
        let free = fs2::available_space(temporary.path())?;
        if expected.is_some_and(|size| free < size.saturating_add(1024 * 1024 * 1024)) {
            return Err(Error::Runtime(
                "APK cache requires download size plus 1 GiB reserve".into(),
            ));
        }
        let mut partial = tempfile::NamedTempFile::new_in(temporary.path())?;
        let mut request = Request::get(&self.latest.url, APK_LIMIT);
        request.timeout = Duration::from_secs(180);
        request.exact_url = true;
        request.required_status = Some(200);
        let response = self
            .client
            .download(
                &request,
                &mut CancelWriter {
                    file: partial.as_file_mut(),
                    cancel: self.cancel,
                },
            )
            .map_err(|error| {
                if self.cancel.is_cancelled() {
                    Error::Cancelled
                } else {
                    error
                }
            })?;
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if response.status != 200
            || response.url != self.latest.url
            || expected
                .is_some_and(|size| partial.as_file().metadata().is_ok_and(|m| m.len() != size))
        {
            return Err(Error::Invalid(
                "APK URL/length changed during download".into(),
            ));
        }
        partial.as_file_mut().flush()?;
        partial.as_file().sync_all()?;
        if apk::read_apk(partial.path())? != self.latest.metadata {
            return Err(Error::Invalid(
                "downloaded APK differs from observed remote manifest".into(),
            ));
        }
        partial
            .persist(&staged.path)
            .map_err(|e| Error::Io(e.error))?;
        Ok(())
    }
}
fn adb<R: ProcessRunner, S: SessionProbe>(
    mumu: &MuMu<R, S>,
    instance: &Instance,
    args: &[&str],
    timeout: Duration,
) -> Result<String> {
    adb_with_start(mumu, instance, args, timeout, &mut || {})
}
fn adb_with_start<R: ProcessRunner, S: SessionProbe>(
    mumu: &MuMu<R, S>,
    instance: &Instance,
    args: &[&str],
    timeout: Duration,
    on_start: &mut dyn FnMut(),
) -> Result<String> {
    let request = adb_invocation(mumu, instance, args, timeout)?;
    on_start();
    let output = mumu.runner.run(&request)?;
    String::from_utf8(output.stdout).map_err(|_| Error::Invalid("ADB output is not UTF8".into()))
}
fn adb_invocation<R: ProcessRunner, S: SessionProbe>(
    mumu: &MuMu<R, S>,
    instance: &Instance,
    args: &[&str],
    timeout: Duration,
) -> Result<crate::process::Invocation> {
    mumu.check_session(instance.index)?;
    let address = instance
        .address
        .as_deref()
        .ok_or_else(|| Error::Runtime("MuMu ADB address unavailable".into()))?;
    let mut arguments = vec!["-s", address];
    arguments.extend_from_slice(args);
    Ok(invocation(
        &mumu.root.join("nx_main/adb.exe"),
        &arguments,
        timeout,
    ))
}
fn installed_release<R: ProcessRunner, S: SessionProbe>(
    mumu: &MuMu<R, S>,
    instance: &Instance,
    installed: &ApkInfo,
    dumpsys: &str,
) -> Result<Option<(String, game_delta::InstalledRelease)>> {
    let Some(signer) = game_delta::signer_sha256(dumpsys) else {
        return Ok(None);
    };
    let timeout = Duration::from_secs(10);
    let paths = adb(mumu, instance, &["shell", "pm", "path", PACKAGE], timeout)?;
    let Some(path) = game_delta::base_apk_path(&paths) else {
        return Ok(None);
    };
    let request = adb_invocation(
        mumu,
        instance,
        &["exec-out", "unzip", "-p", path, "AndroidManifest.xml"],
        timeout,
    )?;
    let manifest = mumu.runner.run(&request)?.stdout;
    if &apk::read_manifest(&manifest)? != installed {
        return Ok(None);
    }
    let Some(version) = apk::launcher_version(&manifest)? else {
        return Ok(None);
    };
    let size = adb(
        mumu,
        instance,
        &["shell", "stat", "-c", "%s", path],
        timeout,
    )?;
    let size = size
        .trim()
        .parse()
        .map_err(|_| Error::Invalid("installed APK size unavailable".into()))?;
    Ok(Some((
        path.into(),
        game_delta::InstalledRelease {
            version,
            signer,
            size,
        },
    )))
}
/// Read-only evidence for explicit recovery of an uncertain installation.
/// The caller must use the frozen MuMu root and instance identity and retain occupancy.
/// A failed observation is never evidence that installation stopped or may be replayed.
pub fn verify_install_target<R: ProcessRunner, S: SessionProbe>(
    mumu: &MuMu<R, S>,
    expected: &Instance,
    target: &ApkInfo,
) -> Result<ApkInfo> {
    crate::require_windows()?;
    if target.package != PACKAGE || !expected.running || expected.address.is_none() {
        return Err(Error::Invalid(
            "invalid frozen APK recovery identity".into(),
        ));
    }
    let verify_identity = || -> Result<()> {
        if mumu.instances()?.iter().find(|i| i.index == expected.index) != Some(expected) {
            return Err(Error::Runtime(
                "MuMu recovery instance identity changed or is closed".into(),
            ));
        }
        Ok(())
    };
    verify_identity()?;
    let actual = installed_info(
        &adb(
            mumu,
            expected,
            &["shell", "dumpsys", "package", PACKAGE],
            Duration::from_secs(10),
        )?,
        PACKAGE,
    )?;
    verify_identity()?;
    if &actual != target {
        return Err(Error::Runtime(
            "installed APK does not confirm recovery target".into(),
        ));
    }
    Ok(actual)
}
/// The caller holds same-instance coordinator occupancy for the complete call; failures stay per-profile.
pub fn process<R: ProcessRunner, S: SessionProbe>(
    mumu: &MuMu<R, S>,
    client: &dyn Client,
    latest: LatestApk,
    plan: &UpdatePlan,
    cancel: &Cancellation,
    on_install: &mut dyn FnMut(&InstallNotice) -> Result<()>,
) -> Result<UpdateReport> {
    crate::require_windows()?;
    if latest.metadata.package != PACKAGE {
        return Err(Error::Invalid("unsupported game package".into()));
    }
    if plan.install && cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let instances = mumu.instances()?;
    let mapping = crate::mumu::match_profile_instances(&plan.profiles, &instances);
    let mut artifact = Artifact {
        client,
        latest: &latest,
        cache: &plan.cache_directory,
        downloaded: None,
        failed: false,
        cancel,
    };
    let mut units = Vec::new();
    for ((profile, _), instance) in plan.profiles.iter().zip(mapping) {
        let mut report = UnitReport {
            profile: profile.clone(),
            index: instance.map(|instance| instance.index),
            status: UnitStatus::Unavailable,
            current: None,
            reason: None,
        };
        if plan.exclusions.profiles.contains(profile)
            || report
                .index
                .is_some_and(|index| plan.exclusions.indices.contains(&index))
        {
            report.reason = Some("MuMu instance is isolated for recovery".into());
            units.push(report);
            continue;
        }
        let Some(instance) = instance else {
            report.reason = Some("MuMu name must match one unique, unshared instance".into());
            units.push(report);
            continue;
        };
        let mut install_invoked = false;
        let result = (|| {
            if cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if !instance.running {
                return Err(Error::NotRunning(instance.index));
            }
            let ready = mumu.wait_ready(
                instance,
                cancel,
                Duration::from_secs(60),
                Duration::from_secs(1),
            )?;
            let dump = || {
                adb(
                    mumu,
                    &ready,
                    &["shell", "dumpsys", "package", PACKAGE],
                    Duration::from_secs(10),
                )
            };
            let observed = dump()?;
            let current = installed_info(&observed, PACKAGE)?;
            report.status = comparison(&current, &latest.metadata)?.into();
            report.current = Some(current.clone());
            if plan.install && matches!(report.status, UnitStatus::UpdateRequired) {
                let apk = artifact
                    .get(|directory, destination| {
                        let Some((source_path, release)) =
                            installed_release(mumu, &ready, &current, &observed)?
                        else {
                            return Ok(false);
                        };
                        game_delta::Preparation {
                            client,
                            latest: &latest,
                            runner: &mumu.runner,
                            cancel,
                        }
                        .prepare(
                            &release,
                            directory,
                            destination,
                            |output| {
                                let path = output
                                    .to_str()
                                    .ok_or_else(|| Error::Invalid("nonUTF8 APK path".into()))?;
                                adb(
                                    mumu,
                                    &ready,
                                    &["pull", &source_path, path],
                                    Duration::from_secs(180),
                                )?;
                                Ok(())
                            },
                        )
                    })?
                    .to_path_buf();
                let current = installed_info(&dump()?, PACKAGE)?;
                report.status = comparison(&current, &latest.metadata)?.into();
                report.current = Some(current);
                if matches!(report.status, UnitStatus::UpdateRequired) {
                    if cancel.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    on_install(&InstallNotice {
                        instance: Some(ready.clone()),
                        profile: profile.clone(),
                        instance_index: ready.index,
                        target: latest.metadata.clone(),
                    })?;
                    if cancel.is_cancelled() {
                        return Err(Error::Cancelled);
                    }
                    adb(
                        mumu,
                        &ready,
                        &["shell", "am", "force-stop", PACKAGE],
                        Duration::from_secs(30),
                    )?;
                    let path = apk
                        .to_str()
                        .ok_or_else(|| Error::Invalid("nonUTF8 APK path".into()))?;
                    let output = adb_with_start(
                        mumu,
                        &ready,
                        &["install", "-r", path],
                        Duration::from_secs(900),
                        &mut || install_invoked = true,
                    )?;
                    if !output.lines().any(|line| line.trim() == "Success") {
                        return Err(Error::Runtime(
                            "ADB did not confirm APK install Success".into(),
                        ));
                    }
                    let actual = installed_info(&dump()?, PACKAGE)?;
                    if actual != latest.metadata {
                        return Err(Error::Runtime(
                            "installed APK metadata differs from official target".into(),
                        ));
                    }
                    report.current = Some(actual);
                    report.status = UnitStatus::UpdatedResourcesPending;
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            report.status = match error {
                _ if install_invoked => UnitStatus::RecoveryRequired,
                Error::NotRunning(_) => UnitStatus::NotRunning,
                Error::Cancelled => UnitStatus::Cancelled,
                _ if plan.install => UnitStatus::Error,
                _ => UnitStatus::Unavailable,
            };
            report.reason = Some(error.to_string());
        }
        units.push(report);
    }
    Ok(UpdateReport { latest, units })
}
