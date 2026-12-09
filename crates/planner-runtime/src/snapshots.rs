//! Content-addressed immutable runtime resources. Publish a complete new tree or leave old trees intact.
use crate::{
    Error, Result,
    process::{ProcessRunner, invocation},
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
#[path = "core_archive.rs"]
mod core_archive;

pub const RELEASE_URL: &str =
    "https://api.github.com/repos/MaaAssistantArknights/MaaAssistantArknights/releases/latest";
pub const PATCHED_RELEASE_URL: &str =
    "https://api.github.com/repos/MaaFullAuto/MaaCore-Patches/releases/latest";
pub const NAV_FILES: &[&str] = &[
    "gui/StageActivityV2.json",
    "resource/tasks.json",
    "resource/global/YoStarEN/resource/tasks.json",
    "resource/global/YoStarJP/resource/tasks.json",
    "resource/global/YoStarKR/resource/tasks.json",
    "resource/global/txwy/resource/tasks.json",
    "resource/platform_diff/iOS/resource/tasks.json",
];
pub trait Http: Send + Sync {
    fn download(&self, url: &str, output: &mut dyn Write, max_bytes: u64) -> Result<u64>;
    fn core_archive(&self, _url: &str, _size: u64, _destination: &Path) -> Result<bool> {
        Ok(false)
    }
}

pub use core_archive::selected_core_archive;
pub struct PublicHttp {
    client: reqwest::blocking::Client,
}
impl PublicHttp {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: reqwest::blocking::Client::builder()
                .user_agent("maa-fullauto")
                .https_only(true)
                .connect_timeout(std::time::Duration::from_secs(20))
                .timeout(std::time::Duration::from_secs(180))
                .build()?,
        })
    }
}
impl Http for PublicHttp {
    fn core_archive(&self, url: &str, size: u64, destination: &Path) -> Result<bool> {
        selected_core_archive(
            &crate::http::PublicClient::new()?,
            url,
            size,
            destination,
            &crate::cancellation::Cancellation::new(),
        )?;
        Ok(true)
    }
    fn download(&self, url: &str, output: &mut dyn Write, max_bytes: u64) -> Result<u64> {
        let mut response = self.client.get(url).send()?.error_for_status()?;
        if response.content_length().is_some_and(|s| s > max_bytes) {
            return Err(Error::Invalid("HTTP content exceeds budget".into()));
        }
        let mut buf = [0; 65536];
        let mut count = 0;
        loop {
            let n = response.read(&mut buf)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            if count > max_bytes {
                return Err(Error::Invalid("HTTP download exceeds budget".into()));
            }
            output.write_all(&buf[..n])?;
        }
        Ok(count)
    }
}
fn json(http: &dyn Http, url: &str) -> Result<serde_json::Value> {
    let mut bytes = Vec::new();
    http.download(url, &mut bytes, 16 * 1024 * 1024)?;
    Ok(serde_json::from_slice(
        bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes),
    )?)
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Core,
    PatchedCore,
    Resource,
    HotUpdate,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub id: String,
    pub directory: PathBuf,
    pub kind: Kind,
    pub core_version: Option<String>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u32,
    id: String,
    kind: Kind,
    core_version: Option<String>,
}
pub struct Pin {
    pub snapshot: Snapshot,
    _lock: File,
}
pub struct ResolvedCore {
    pub library: PathBuf,
    pub version: String,
    pub base_resource_root: Option<PathBuf>,
    pub pins: Vec<Pin>,
    pub custom: bool,
}
pub struct SnapshotStore {
    root: PathBuf,
}
impl SnapshotStore {
    pub fn new(root: &Path) -> Result<Self> {
        let root = std::path::absolute(root)?;
        fs::create_dir_all(&root)?;
        reject_links(&root)?;
        fs::create_dir_all(root.join(".pins"))?;
        Ok(Self { root })
    }
    fn lock(&self) -> Result<File> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join(".publish.lock"))?;
        file.lock_exclusive()?;
        Ok(file)
    }
    fn receipt_pin(&self, path: &Path) -> Option<Pin> {
        reject_links(path).ok()?;
        let mut id = String::new();
        File::open(path)
            .ok()?
            .take(65)
            .read_to_string(&mut id)
            .ok()?;
        self.pin(&id).ok()
    }
    fn record_receipt(&self, path: &Path, pin: &Pin) -> Result<()> {
        let mut record = tempfile::NamedTempFile::new_in(&self.root)?;
        record.write_all(pin.snapshot.id.as_bytes())?;
        record.as_file().sync_all()?;
        record.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
    // Republish a verified old layout under its new content identity. Never edit a pinned tree.
    fn slim_core(&self, pin: Pin) -> Result<Pin> {
        let lib = pin.snapshot.directory.join("data/lib");
        if fs::read_dir(&lib)?
            .all(|entry| entry.is_ok_and(|entry| core_library(Path::new(&entry.file_name()))))
        {
            return Ok(pin);
        }
        let staging = tempfile::tempdir_in(&self.root)?;
        let destination = staging.path().join("payload/data");
        fs::create_dir_all(destination.join("lib"))?;
        copy_tree(
            &pin.snapshot.directory.join("data/resource"),
            &destination.join("resource"),
        )?;
        for entry in fs::read_dir(lib)? {
            let entry = entry?;
            if core_library(Path::new(&entry.file_name())) {
                fs::copy(
                    entry.path(),
                    destination.join("lib").join(entry.file_name()),
                )?;
            }
        }
        self.publish_staged(staging, Kind::Core, pin.snapshot.core_version.as_deref())
    }
    pub fn pin(&self, id: &str) -> Result<Pin> {
        if id.len() != 64
            || !id
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        {
            return Err(Error::Invalid("invalid snapshot id".into()));
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.root.join(".pins").join(format!("{id}.lock")))?;
        FileExt::lock_shared(&lock)?;
        let root = self.root.join(id);
        reject_links(&root)?;
        let manifest: Manifest = serde_json::from_slice(&fs::read(root.join("manifest.json"))?)?;
        if manifest.format != 1
            || manifest.id != id
            || tree_hash(
                &root.join("payload"),
                &manifest.kind,
                manifest.core_version.as_deref(),
            )? != id
        {
            return Err(Error::Invalid("snapshot manifest/content mismatch".into()));
        }
        // Explicit reuse stamp; filesystem access times are optional on Windows.
        let _ = lock.set_modified(std::time::SystemTime::now());
        Ok(Pin {
            snapshot: Snapshot {
                id: id.into(),
                directory: root.join("payload"),
                kind: manifest.kind,
                core_version: manifest.core_version,
            },
            _lock: lock,
        })
    }
    /// Cache cleanup must use this method, never delete a snapshot behind a live Pin.
    pub fn remove_unpinned(&self, id: &str) -> Result<bool> {
        let _publish = self.lock()?;
        let pin = self.pin(id)?;
        drop(pin);
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.root.join(".pins").join(format!("{id}.lock")))?;
        if lock.try_lock_exclusive().is_err() {
            return Ok(false);
        }
        fs::remove_dir_all(self.root.join(id))?;
        Ok(true)
    }
    pub fn publish_tree(&self, source: &Path, kind: Kind, version: Option<&str>) -> Result<Pin> {
        let _lock = self.lock()?;
        let staging = tempfile::tempdir_in(&self.root)?;
        let payload = staging.path().join("payload");
        copy_tree(source, &payload)?;
        self.publish_staged(staging, kind, version)
    }
    fn publish_staged(
        &self,
        staging: tempfile::TempDir,
        kind: Kind,
        version: Option<&str>,
    ) -> Result<Pin> {
        let id = tree_hash(&staging.path().join("payload"), &kind, version)?;
        let manifest = Manifest {
            format: 1,
            id: id.clone(),
            kind,
            core_version: version.map(str::to_owned),
        };
        write_sync(
            &staging.path().join("manifest.json"),
            &serde_json::to_vec(&manifest)?,
        )?;
        let destination = self.root.join(&id);
        if !destination.exists() {
            fs::rename(staging.path(), &destination)?;
        }
        self.pin(&id)
    }
    /// Checks the official stable release and reuses only a verified snapshot of the same archive.
    pub fn prepare_latest_core(&self, http: &dyn Http, probe: &dyn CoreProbe) -> Result<Pin> {
        let release = json(http, RELEASE_URL)?;
        if release.get("draft").and_then(|v| v.as_bool()) != Some(false)
            || release.get("prerelease").and_then(|v| v.as_bool()) != Some(false)
        {
            return Err(Error::Invalid("latest Core release is not stable".into()));
        }
        let tag = release
            .get("tag_name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::Invalid("missing Core release tag".into()))?;
        let version = tag.strip_prefix('v').unwrap_or(tag);
        let parts: Vec<_> = version.split('.').collect();
        if parts.len() != 3
            || parts
                .iter()
                .any(|p| p.is_empty() || !p.bytes().all(|c| c.is_ascii_digit()))
        {
            return Err(Error::Invalid("invalid stable Core version".into()));
        }
        let name = format!("MAA-v{version}-win-x64.zip");
        let assets = release
            .get("assets")
            .and_then(|v| v.as_array())
            .ok_or_else(|| Error::Invalid("missing release assets".into()))?;
        let matches: Vec<_> = assets
            .iter()
            .filter(|v| v.get("name").and_then(|n| n.as_str()) == Some(&name))
            .collect();
        if matches.len() != 1 {
            return Err(Error::Invalid(
                "latest release lacks unique Windows x64 archive".into(),
            ));
        }
        let asset = matches[0];
        let url = asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::Invalid("missing asset URL".into()))?;
        if !url.starts_with(
            "https://github.com/MaaAssistantArknights/MaaAssistantArknights/releases/download/",
        ) {
            return Err(Error::Invalid("Core asset URL is not official".into()));
        }
        let digest = asset.get("digest").and_then(|v| v.as_str());
        let receipt = digest
            .and_then(|value| value.strip_prefix("sha256:"))
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
            .map(|hash| self.root.join(format!(".core-{hash}.ref")));
        let _lock = self.lock()?;
        if let Some(path) = &receipt
            && let Some(pin) = self.receipt_pin(path)
            && pin.snapshot.kind == Kind::Core
            && pin.snapshot.core_version.as_deref() == Some(version)
        {
            let previous = pin.snapshot.id.clone();
            let pin = self.slim_core(pin)?;
            if pin.snapshot.id != previous {
                self.record_receipt(path, &pin)?;
            }
            return Ok(pin);
        }
        // Older releases published verified snapshots without archive receipts.
        // Migrate only when no archive identity has ever been recorded.
        let entries = fs::read_dir(&self.root)?.collect::<std::io::Result<Vec<_>>>()?;
        if !entries
            .iter()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".core-"))
        {
            for entry in entries {
                let id = entry.file_name().to_string_lossy().into_owned();
                if let Ok(pin) = self.pin(&id)
                    && pin.snapshot.kind == Kind::Core
                    && pin.snapshot.core_version.as_deref() == Some(version)
                    && probe
                        .version(&pin.snapshot.directory.join("data/lib/MaaCore.dll"))?
                        .trim_start_matches('v')
                        == version
                {
                    return self.slim_core(pin);
                }
            }
        }
        let staging = tempfile::tempdir_in(&self.root)?;
        let archive = staging.path().join("core.zip");
        let expected = asset.get("size").and_then(|v| v.as_u64());
        let partial = if let Some(expected) = expected {
            http.core_archive(url, expected, &archive)?
        } else {
            false
        };
        if !partial {
            let mut file = File::create(&archive)?;
            let size = http.download(url, &mut file, 2 * 1024 * 1024 * 1024)?;
            file.sync_all()?;
            drop(file);
            if expected.is_some_and(|expected| expected != size) {
                return Err(Error::Invalid("Core asset size mismatch".into()));
            }
            if let Some(digest) = digest
                && digest != format!("sha256:{}", file_hash(&archive)?)
            {
                return Err(Error::Invalid("Core asset SHA256 mismatch".into()));
            }
        }
        let unpacked = staging.path().join("unpacked");
        extract_zip_where(&archive, &unpacked, core_member)?;
        if !unpacked.join("MaaCore.dll").is_file()
            || !unpacked.join("resource/version.json").is_file()
        {
            return Err(Error::Invalid("invalid Core package layout".into()));
        }
        let payload = staging.path().join("payload");
        fs::create_dir_all(payload.join("data"))?;
        fs::rename(unpacked.join("resource"), payload.join("data/resource"))?;
        fs::rename(&unpacked, payload.join("data/lib"))?;
        let actual = probe.version(&payload.join("data/lib/MaaCore.dll"))?;
        if actual.trim_start_matches('v') != version {
            return Err(Error::Invalid(
                "installed Core version differs from latest release".into(),
            ));
        }
        fs::remove_file(archive)?;
        let pin = self.publish_staged(staging, Kind::Core, Some(version))?;
        if let Some(path) = receipt {
            self.record_receipt(&path, &pin)?;
        }
        Ok(pin)
    }
    /// Checks the MaaCore-Patches stable release and reuses only a verified snapshot of the same archive.
    pub fn prepare_latest_patched_core(
        &self,
        http: &dyn Http,
        probe: &dyn CoreProbe,
    ) -> Result<Pin> {
        let release = json(http, PATCHED_RELEASE_URL)?;
        if release.get("draft").and_then(|v| v.as_bool()) != Some(false)
            || release.get("prerelease").and_then(|v| v.as_bool()) != Some(false)
        {
            return Err(Error::Invalid(
                "latest patched Core release is not stable".into(),
            ));
        }
        let tag = release
            .get("tag_name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::Invalid("missing patched Core release tag".into()))?;
        let version = parse_patched_tag(tag)?;
        let assets = release
            .get("assets")
            .and_then(|v| v.as_array())
            .ok_or_else(|| Error::Invalid("missing patched release assets".into()))?;
        let matches: Vec<_> = assets
            .iter()
            .filter(|v| {
                v.get("name").and_then(|n| n.as_str()) == Some("MaaCore-custom-win-x64.zip")
            })
            .collect();
        if matches.len() != 1 {
            return Err(Error::Invalid(
                "latest patched release lacks unique MaaCore-custom-win-x64.zip archive".into(),
            ));
        }
        let asset = matches[0];
        let url = asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| Error::Invalid("missing patched asset URL".into()))?;
        if !url.starts_with("https://github.com/MaaFullAuto/MaaCore-Patches/releases/download/") {
            return Err(Error::Invalid(
                "patched Core asset URL is not from MaaFullAuto/MaaCore-Patches".into(),
            ));
        }
        let digest = asset.get("digest").and_then(|v| v.as_str());
        let receipt = digest
            .and_then(|value| value.strip_prefix("sha256:"))
            .filter(|hash| hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
            .map(|hash| self.root.join(format!(".patched-core-{hash}.ref")));
        let _lock = self.lock()?;
        if let Some(path) = &receipt
            && let Some(pin) = self.receipt_pin(path)
            && pin.snapshot.kind == Kind::PatchedCore
            && pin.snapshot.core_version.as_deref() == Some(version.as_str())
        {
            return Ok(pin);
        }
        let staging = tempfile::tempdir_in(&self.root)?;
        let archive = staging.path().join("patched-core.zip");
        let expected = asset.get("size").and_then(|v| v.as_u64());
        let mut file = File::create(&archive)?;
        let size = http.download(url, &mut file, 512 * 1024 * 1024)?;
        file.sync_all()?;
        drop(file);
        if expected.is_some_and(|expected| expected != size) {
            return Err(Error::Invalid("patched Core asset size mismatch".into()));
        }
        if let Some(digest) = digest
            && digest != format!("sha256:{}", file_hash(&archive)?)
        {
            return Err(Error::Invalid("patched Core asset SHA256 mismatch".into()));
        }
        let unpacked = staging.path().join("unpacked");
        extract_zip_where(&archive, &unpacked, core_library)?;
        if !unpacked.join("MaaCore.dll").is_file() {
            return Err(Error::Invalid("invalid patched Core package layout".into()));
        }
        let payload = staging.path().join("payload");
        fs::create_dir_all(payload.join("data"))?;
        fs::rename(&unpacked, payload.join("data/lib"))?;
        let actual = probe.version(&payload.join("data/lib/MaaCore.dll"))?;
        if actual.trim_start_matches('v') != version {
            return Err(Error::Invalid(
                "installed patched Core version differs from latest release".into(),
            ));
        }
        fs::remove_file(archive)?;
        let pin = self.publish_staged(staging, Kind::PatchedCore, Some(&version))?;
        if let Some(path) = receipt {
            self.record_receipt(&path, &pin)?;
        }
        Ok(pin)
    }
    /// Validates a developer-provided MaaCore DLL override (no symlink/junction ancestors) and probes its version.
    pub fn verify_custom_core(path: &Path, probe: &dyn CoreProbe) -> Result<String> {
        if !path.is_absolute() {
            return Err(Error::Invalid(
                "custom Core library path must be absolute".into(),
            ));
        }
        crate::cache::reject_reparse(path)?;
        if !path.is_file() {
            return Err(Error::Invalid(
                "custom Core library file does not exist".into(),
            ));
        }
        let version = probe.version(path)?;
        let trimmed = version.trim().trim_start_matches('v');
        if trimmed.is_empty() {
            return Err(Error::Invalid(
                "custom Core library returned an empty version".into(),
            ));
        }
        Ok(trimmed.to_owned())
    }
    /// Resolves Core according to `core_mode` (`Patched` or `Official`), or an optional local dev override.
    /// When `resource_dir` is absent, the official Core snapshot is prepared/reused to supply base
    /// `data/resource` (OCR models, onnx, minitouch, etc.) for official MaaResource updates.
    pub fn resolve_core(
        &self,
        mode: planner_core::config::CoreMode,
        override_library: Option<&Path>,
        resource_dir: Option<&Path>,
        http: &dyn Http,
        probe: &dyn CoreProbe,
    ) -> Result<ResolvedCore> {
        if let Some(custom_path) = override_library {
            let version = Self::verify_custom_core(custom_path, probe)?;
            if resource_dir.is_some() {
                return Ok(ResolvedCore {
                    library: custom_path.to_path_buf(),
                    version,
                    base_resource_root: None,
                    pins: Vec::new(),
                    custom: true,
                });
            }
            let base_pin = self.prepare_latest_core(http, probe)?;
            let base_resource_root = base_pin.snapshot.directory.join("data");
            return Ok(ResolvedCore {
                library: custom_path.to_path_buf(),
                version,
                base_resource_root: Some(base_resource_root),
                pins: vec![base_pin],
                custom: true,
            });
        }
        if mode == planner_core::config::CoreMode::Patched {
            let patched_pin = self.prepare_latest_patched_core(http, probe)?;
            let version = patched_pin.snapshot.core_version.clone().ok_or_else(|| {
                Error::Invalid("prepared patched Core lacks verified version".into())
            })?;
            let library = patched_pin.snapshot.directory.join("data/lib/MaaCore.dll");
            if resource_dir.is_some() {
                return Ok(ResolvedCore {
                    library,
                    version,
                    base_resource_root: None,
                    pins: vec![patched_pin],
                    custom: false,
                });
            }
            let base_pin = self.prepare_latest_core(http, probe)?;
            let base_resource_root = base_pin.snapshot.directory.join("data");
            return Ok(ResolvedCore {
                library,
                version,
                base_resource_root: Some(base_resource_root),
                pins: vec![patched_pin, base_pin],
                custom: false,
            });
        }
        let pin = self.prepare_latest_core(http, probe)?;
        let version = pin
            .snapshot
            .core_version
            .clone()
            .ok_or_else(|| Error::Invalid("prepared Core lacks verified version".into()))?;
        let data = pin.snapshot.directory.join("data");
        Ok(ResolvedCore {
            library: data.join("lib/MaaCore.dll"),
            version,
            base_resource_root: Some(data),
            pins: vec![pin],
            custom: false,
        })
    }
    pub fn prepare_hot_update(&self, http: &dyn Http, api_url: &str) -> Result<Pin> {
        let _lock = self.lock()?;
        let staging = tempfile::tempdir_in(&self.root)?;
        let payload = staging.path().join("payload");
        fs::create_dir_all(&payload)?;
        for name in NAV_FILES {
            let value = json(http, &format!("{}/{name}", api_url.trim_end_matches('/')))?;
            if !value.is_object() {
                return Err(Error::Invalid(format!(
                    "hot update {name} is not an object"
                )));
            }
            write_sync(&payload.join(name), &serde_json::to_vec(&value)?)?;
        }
        self.publish_staged(staging, Kind::HotUpdate, None)
    }
    /// Incremental resource packs merge into a copied base and atomically publish a new immutable snapshot.
    pub fn update_resources(
        &self,
        base: &Path,
        http: &dyn Http,
        version_url: &str,
        archive_url: &str,
        prefix: &str,
    ) -> Result<Pin> {
        let version = json(http, version_url)?;
        let observed = resource_time(&version)?;
        let _lock = self.lock()?;
        let base_hash = tree_hash(base, &Kind::Resource, None)?;
        let current = resource_time(&serde_json::from_slice(&fs::read(
            base.join("version.json"),
        )?)?)?;
        let key = Sha256::digest(serde_json::to_vec(&(
            &base_hash,
            version_url,
            archive_url,
            prefix,
            &version,
        ))?);
        let receipt = self.root.join(format!(".resource-{key:x}.ref"));
        if let Some(pin) = self.receipt_pin(&receipt)
            && pin.snapshot.kind == Kind::Resource
        {
            return Ok(pin);
        }
        let staging = tempfile::tempdir_in(&self.root)?;
        let payload = staging.path().join("payload/resource");
        copy_tree(base, &payload)?;
        if tree_hash(&payload, &Kind::Resource, None)? != base_hash {
            return Err(Error::Invalid(
                "base resources changed while copying; retry".into(),
            ));
        }
        if observed > current {
            let archive = staging.path().join("resources.zip");
            let mut output = File::create(&archive)?;
            http.download(archive_url, &mut output, 2 * 1024 * 1024 * 1024)?;
            output.sync_all()?;
            drop(output);
            let unpacked = staging.path().join("unpacked");
            extract_zip(&archive, &unpacked)?;
            let relative = safe_path(prefix)?;
            let resource = unpacked.join(relative);
            let packaged = resource_time(&serde_json::from_slice(&fs::read(
                resource.join("version.json"),
            )?)?)?;
            if packaged != observed {
                return Err(Error::Invalid(
                    "resource version changed between observation and archive; retry maintenance"
                        .into(),
                ));
            }
            merge_tree(&resource, &payload)?;
            fs::remove_file(archive)?;
            fs::remove_dir_all(unpacked)?;
        }
        let pin = self.publish_staged(staging, Kind::Resource, None)?;
        self.record_receipt(&receipt, &pin)?;
        Ok(pin)
    }
}

fn parse_patched_tag(tag: &str) -> Result<String> {
    let trimmed = tag.strip_prefix('v').unwrap_or(tag);
    let (upstream, patch_str) = trimmed
        .split_once("-patches.")
        .or_else(|| trimmed.split_once("+patches."))
        .ok_or_else(|| Error::Invalid("invalid patched Core release tag".into()))?;
    let parts: Vec<_> = upstream.split('.').collect();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|c| c.is_ascii_digit()))
        || patch_str.is_empty()
        || !patch_str.bytes().all(|c| c.is_ascii_digit())
    {
        return Err(Error::Invalid("invalid patched Core version".into()));
    }
    Ok(format!("{upstream}+patches.{patch_str}"))
}

fn core_library(path: &Path) -> bool {
    path.parent()
        .is_some_and(|parent| parent.as_os_str().is_empty())
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                let name = name.to_ascii_lowercase();
                name.ends_with("_maa.dll")
                    || matches!(
                        name.as_str(),
                        "maacore.dll"
                            | "maaadbcontrolunit.dll"
                            | "maawin32controlunit.dll"
                            | "maautils.dll"
                            | "directml.dll"
                            | "dxcompiler.dll"
                            | "dxil.dll"
                    )
            })
}

fn core_member(path: &Path) -> bool {
    path.starts_with("resource") || core_library(path)
}
fn resource_time(value: &serde_json::Value) -> Result<chrono::NaiveDateTime> {
    let time = value
        .get("last_updated")
        .and_then(|v| v.as_str())
        .ok_or_else(|| Error::Invalid("missing resource timestamp".into()))?;
    chrono::NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H:%M:%S%.f")
        .map_err(|_| Error::Invalid("invalid Shanghai resource timestamp".into()))
}
pub trait CoreProbe: Send + Sync {
    fn version(&self, library: &Path) -> Result<String>;
}
pub struct WorkerProbe<R> {
    pub executable: PathBuf,
    pub runner: R,
}
impl<R: ProcessRunner> CoreProbe for WorkerProbe<R> {
    fn version(&self, library: &Path) -> Result<String> {
        let mut call = invocation(
            &self.executable,
            &["--probe"],
            std::time::Duration::from_secs(30),
        );
        call.args.push(library.as_os_str().into());
        let output = self.runner.run(&call)?;
        let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        value
            .get("core_version")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .ok_or_else(|| Error::Invalid("worker probe did not return Core version".into()))
    }
}
fn write_sync(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
fn file_hash(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut block = [0; 65536];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        hasher.update(&block[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}
fn reject_links(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(Error::Invalid(
                "reparse points are not allowed in managed snapshots".into(),
            ));
        }
    }
    if meta.file_type().is_symlink() {
        return Err(Error::Invalid(
            "symlinks are not allowed in snapshots".into(),
        ));
    }
    Ok(())
}
fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    reject_links(source)?;
    fs::create_dir_all(target)?;
    merge_tree(source, target)
}
fn merge_tree(source: &Path, target: &Path) -> Result<()> {
    reject_links(source)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        reject_links(&path)?;
        let name = entry.file_name();
        safe_path(&name.to_string_lossy())?;
        let target = target.join(name);
        if entry.file_type()?.is_dir() {
            copy_tree(&path, &target)?;
        } else if entry.file_type()?.is_file() {
            let mut input = File::open(path)?;
            let mut output = File::create(target)?;
            std::io::copy(&mut input, &mut output)?;
            output.sync_all()?;
        } else {
            return Err(Error::Invalid(
                "snapshot contains a non-regular file".into(),
            ));
        }
    }
    Ok(())
}
fn tree_hash(root: &Path, kind: &Kind, version: Option<&str>) -> Result<String> {
    fn visit(root: &Path, path: &Path, files: &mut Vec<(String, String)>) -> Result<()> {
        reject_links(path)?;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let path = entry.path();
            reject_links(&path)?;
            if path.is_dir() {
                visit(root, &path, files)?;
            } else if path.is_file() {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .ok_or_else(|| Error::Invalid("non-UTF8 snapshot filename".into()))?
                    .replace('\\', "/");
                safe_path(&relative)?;
                files.push((relative, file_hash(&path)?));
            } else {
                return Err(Error::Invalid("non-regular snapshot member".into()));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    visit(root, root, &mut files)?;
    files.sort();
    let bytes = serde_json::to_vec(&(kind, version, files))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}
pub fn safe_component(part: &str) -> Result<()> {
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_uppercase();
    let serial = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if part.is_empty()
        || part == "."
        || part == ".."
        || part.encode_utf16().count() > 255
        || part.ends_with(['.', ' '])
        || part
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        || serial
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
    {
        return Err(Error::Invalid(format!(
            "unsafe Windows archive component {part:?}"
        )));
    }
    Ok(())
}
pub fn safe_path(name: &str) -> Result<PathBuf> {
    if name.is_empty()
        || name.encode_utf16().count() > 2048
        || name.starts_with('/')
        || name.contains(['\\', ':', '\0'])
    {
        return Err(Error::Invalid("unsafe archive path".into()));
    }
    let mut result = PathBuf::new();
    for part in name.strip_suffix('/').unwrap_or(name).split('/') {
        safe_component(part)?;
        result.push(part);
    }
    Ok(result)
}
pub(crate) struct ZipDirectory {
    pub(crate) entries: u64,
    pub(crate) offset: u64,
    pub(crate) size: u64,
    pub(crate) trailer_start: u64,
}

pub(crate) fn zip_directory(reader: &mut (impl Read + Seek)) -> Result<ZipDirectory> {
    let length = reader.seek(SeekFrom::End(0))?;
    let tail_length = length.min(65557);
    reader.seek(SeekFrom::End(-(tail_length as i64)))?;
    let mut tail = vec![0; tail_length as usize];
    reader.read_exact(&mut tail)?;
    let end = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|p| {
            tail.get(*p..*p + 4) == Some(b"PK\x05\x06")
                && *p + 22 + u16::from_le_bytes([tail[*p + 20], tail[*p + 21]]) as usize
                    == tail.len()
        })
        .ok_or_else(|| Error::Invalid("ZIP end directory missing".into()))?;
    let u16v = |offset| u16::from_le_bytes([tail[end + offset], tail[end + offset + 1]]);
    let count16 = u16v(10);
    if u16v(4) != 0 || u16v(6) != 0 || u16v(8) != count16 {
        return Err(Error::Invalid("multi-disk ZIP rejected".into()));
    }
    let absolute_end = length - tail_length + end as u64;
    let locator = if absolute_end >= 20 {
        reader.seek(SeekFrom::Start(absolute_end - 20))?;
        let mut bytes = [0; 20];
        reader.read_exact(&mut bytes)?;
        (bytes[..4] == *b"PK\x06\x07").then_some(bytes)
    } else {
        None
    };
    let size32 = u32::from_le_bytes(tail[end + 12..end + 16].try_into().unwrap());
    let offset32 = u32::from_le_bytes(tail[end + 16..end + 20].try_into().unwrap());
    let directory = if let Some(locator) = locator {
        let disk = u32::from_le_bytes(locator[4..8].try_into().unwrap());
        let offset = u64::from_le_bytes(locator[8..16].try_into().unwrap());
        let disks = u32::from_le_bytes(locator[16..20].try_into().unwrap());
        if disk != 0 || disks != 1 || offset > absolute_end.saturating_sub(76) {
            return Err(Error::Invalid(
                "invalid ZIP64 locator or multi-disk layout".into(),
            ));
        }
        reader.seek(SeekFrom::Start(offset))?;
        let mut record = [0; 56];
        reader.read_exact(&mut record)?;
        let u32v = |p| u32::from_le_bytes(record[p..p + 4].try_into().unwrap());
        let u64v = |p| u64::from_le_bytes(record[p..p + 8].try_into().unwrap());
        let size = u64v(4);
        let count = u64v(32);
        if record[..4] != *b"PK\x06\x06"
            || !(44..=1024 * 1024).contains(&size)
            || offset.checked_add(size).and_then(|v| v.checked_add(12)) != Some(absolute_end - 20)
            || u32v(16) != 0
            || u32v(20) != 0
            || u64v(24) != count
            || (count16 != u16::MAX && count != count16 as u64)
        {
            return Err(Error::Invalid("invalid ZIP64 end directory".into()));
        }
        let directory_size = u64v(40);
        let directory_offset = u64v(48);
        if (size32 != u32::MAX && u64::from(size32) != directory_size)
            || (offset32 != u32::MAX && u64::from(offset32) != directory_offset)
        {
            return Err(Error::Invalid(
                "inconsistent ZIP64 directory location".into(),
            ));
        }
        ZipDirectory {
            entries: count,
            offset: directory_offset,
            size: directory_size,
            trailer_start: offset,
        }
    } else {
        if count16 == u16::MAX || size32 == u32::MAX || offset32 == u32::MAX {
            return Err(Error::Invalid("ZIP64 locator missing".into()));
        }
        ZipDirectory {
            entries: count16.into(),
            offset: offset32.into(),
            size: size32.into(),
            trailer_start: absolute_end,
        }
    };
    if directory.entries > 100000 {
        return Err(Error::Invalid("archive entry budget exceeded".into()));
    }
    Ok(directory)
}

/// Compare the authoritative count with the parsed archive before using names,
/// since ZipArchive silently deduplicates identical members.
pub fn checked_zip<R: Read + Seek>(mut reader: R) -> Result<zip::ZipArchive<R>> {
    let directory = zip_directory(&mut reader)?;
    reader.seek(SeekFrom::Start(0))?;
    let archive = zip::ZipArchive::new(reader)?;
    if directory.offset.checked_add(archive.offset()) != Some(archive.central_directory_start()) {
        return Err(Error::Invalid(
            "inconsistent ZIP central directory offset".into(),
        ));
    }
    if archive.len() as u64 != directory.entries {
        return Err(Error::Invalid(
            "duplicate ZIP members or inconsistent directory count".into(),
        ));
    }
    Ok(archive)
}
pub fn extract_zip(archive: &Path, destination: &Path) -> Result<()> {
    extract_zip_where(archive, destination, |_| true)
}

fn extract_zip_where(
    archive: &Path,
    destination: &Path,
    include: impl Fn(&Path) -> bool,
) -> Result<()> {
    if destination.exists() {
        return Err(Error::Invalid("archive destination must be new".into()));
    }
    let mut zip = checked_zip(File::open(archive)?)?;
    if zip.len() > 100_000 {
        return Err(Error::Invalid("archive entry budget exceeded".into()));
    }
    let mut members = Vec::new();
    let mut seen = BTreeSet::new();
    let mut size = 0_u64;
    for i in 0..zip.len() {
        let name = zip
            .name_for_index(i)
            .ok_or_else(|| Error::Invalid("missing ZIP member".into()))?;
        let relative = safe_path(name)?;
        let key: String = {
            use unicode_casefold::UnicodeCaseFold;
            relative.to_string_lossy().as_ref().case_fold().collect()
        };
        if !seen.insert(key) {
            return Err(Error::Invalid("duplicate/case-aliased archive path".into()));
        }
        if !include(&relative) {
            continue;
        }
        let entry = zip.by_index(i)?;
        let mode = entry.unix_mode().unwrap_or(0) & 0o170000;
        if ![0, 0o040000, 0o100000].contains(&mode) {
            return Err(Error::Invalid(
                "archive contains symlink or special file".into(),
            ));
        }
        size = size
            .checked_add(entry.size())
            .ok_or_else(|| Error::Invalid("archive size overflow".into()))?;
        if size > 4 * 1024 * 1024 * 1024 {
            return Err(Error::Invalid("unpacked archive exceeds budget".into()));
        }
        members.push((i, relative, entry.is_dir(), entry.size()));
    }
    fs::create_dir_all(destination)?;
    for (i, relative, directory, size) in members {
        let target = destination.join(relative);
        if directory {
            fs::create_dir_all(target)?;
            continue;
        }
        fs::create_dir_all(target.parent().unwrap())?;
        let mut output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(target)?;
        let mut entry = zip.by_index(i)?;
        let copied = std::io::copy(&mut entry.by_ref().take(size + 1), &mut output)?;
        if copied != size {
            return Err(Error::Invalid("archive entry size mismatch".into()));
        }
        output.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoNetworkHttp;
    impl Http for NoNetworkHttp {
        fn download(&self, _url: &str, _output: &mut dyn Write, _max_bytes: u64) -> Result<u64> {
            Err(Error::Runtime("unexpected network download".into()))
        }
    }

    struct StaticProbe(&'static str);
    impl CoreProbe for StaticProbe {
        fn version(&self, _library: &Path) -> Result<String> {
            Ok(self.0.into())
        }
    }

    #[test]
    fn resolve_core_uses_custom_library_without_network_when_resource_dir_is_set() {
        let root = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(&root.path().join("snapshots")).unwrap();
        let dll = root.path().join("custom/MaaCore.dll");
        fs::create_dir_all(dll.parent().unwrap()).unwrap();
        fs::write(&dll, b"custom-core").unwrap();
        let resource_dir = root.path().join("resource");
        fs::create_dir_all(&resource_dir).unwrap();

        let resolved = store
            .resolve_core(
                planner_core::config::CoreMode::Patched,
                Some(&dll),
                Some(&resource_dir),
                &NoNetworkHttp,
                &StaticProbe("v6.23.3-custom.1"),
            )
            .unwrap();
        assert!(resolved.custom);
        assert_eq!(resolved.library, dll);
        assert_eq!(resolved.version, "6.23.3-custom.1");
        assert!(resolved.base_resource_root.is_none());
        assert!(resolved.pins.is_empty());

        assert!(
            SnapshotStore::verify_custom_core(Path::new("relative/MaaCore.dll"), &StaticProbe("1"))
                .is_err()
        );
        assert!(
            SnapshotStore::verify_custom_core(&root.path().join("missing.dll"), &StaticProbe("1"))
                .is_err()
        );
        assert!(SnapshotStore::verify_custom_core(&dll, &StaticProbe("   ")).is_err());
    }

    #[test]
    fn resolve_core_patched_mode_downloads_and_caches_from_maacore_patches_release() {
        use std::collections::BTreeMap;
        use std::sync::Mutex;

        struct MapHttp {
            files: BTreeMap<String, Vec<u8>>,
            hits: Mutex<Vec<String>>,
        }
        impl Http for MapHttp {
            fn download(&self, url: &str, output: &mut dyn Write, _max: u64) -> Result<u64> {
                self.hits.lock().unwrap().push(url.to_owned());
                let bytes = self
                    .files
                    .get(url)
                    .ok_or_else(|| Error::Runtime(format!("unexpected URL {url}")))?;
                output.write_all(bytes)?;
                Ok(bytes.len() as u64)
            }
        }

        let mut zip_buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut zip_buf);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("MaaCore.dll", opts).unwrap();
            zip.write_all(b"patched-dll-bytes").unwrap();
            zip.start_file("MaaUtils.dll", opts).unwrap();
            zip.write_all(b"utils-bytes").unwrap();
            zip.start_file("msvc-debug/MaaCore.dll", opts).unwrap();
            zip.write_all(b"ignored-debug").unwrap();
            zip.finish().unwrap();
        }
        let zip_bytes = zip_buf.into_inner();
        let digest = format!("sha256:{}", hex::encode(Sha256::digest(&zip_bytes)));
        let asset_url = "https://github.com/MaaFullAuto/MaaCore-Patches/releases/download/v6.23.3-patches.9/MaaCore-custom-win-x64.zip";
        let release_json = serde_json::json!({
            "draft": false,
            "prerelease": false,
            "tag_name": "v6.23.3-patches.9",
            "assets": [{
                "name": "MaaCore-custom-win-x64.zip",
                "size": zip_bytes.len(),
                "digest": digest,
                "browser_download_url": asset_url,
            }]
        });
        let http = MapHttp {
            files: BTreeMap::from([
                (
                    PATCHED_RELEASE_URL.into(),
                    serde_json::to_vec(&release_json).unwrap(),
                ),
                (asset_url.into(), zip_bytes),
            ]),
            hits: Mutex::new(Vec::new()),
        };

        let root = tempfile::tempdir().unwrap();
        let store = SnapshotStore::new(&root.path().join("snapshots")).unwrap();
        let resource_dir = root.path().join("resource");
        fs::create_dir_all(&resource_dir).unwrap();

        let first = store
            .resolve_core(
                planner_core::config::CoreMode::Patched,
                None,
                Some(&resource_dir),
                &http,
                &StaticProbe("v6.23.3+patches.9"),
            )
            .unwrap();
        assert!(!first.custom);
        assert_eq!(first.version, "6.23.3+patches.9");
        assert!(first.library.is_file());
        assert_eq!(first.pins.len(), 1);
        assert_eq!(first.pins[0].snapshot.kind, Kind::PatchedCore);

        // Second resolve hits receipt cache without re-downloading the archive.
        let second = store
            .resolve_core(
                planner_core::config::CoreMode::Patched,
                None,
                Some(&resource_dir),
                &http,
                &StaticProbe("v6.23.3+patches.9"),
            )
            .unwrap();
        assert_eq!(second.library, first.library);
        let hits = http.hits.lock().unwrap();
        assert_eq!(hits.iter().filter(|u| u.as_str() == asset_url).count(), 1);
    }
}
