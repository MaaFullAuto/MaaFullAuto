//! Retention only for recognized rebuildable layouts. History, news and recovery evidence are never candidates.
use crate::{
    Error, Result,
    snapshots::{Kind, SnapshotStore},
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub enabled: bool,
    pub download_days: u32,
    pub cache_days: u32,
    pub apk_days: u32,
    pub core_keep: usize,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            download_days: 3,
            cache_days: 3,
            apk_days: 1,
            core_keep: 1,
        }
    }
}
impl Policy {
    pub fn validate(&self) -> Result<()> {
        if [self.download_days, self.cache_days, self.apk_days]
            .iter()
            .any(|v| !(1..=3650).contains(v))
            || !(1..=100).contains(&self.core_keep)
        {
            return Err(Error::Invalid(
                "cache retention days must be 1..3650; core_keep 1..100".into(),
            ));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Report {
    pub removed_entries: u64,
    pub freed_bytes: u64,
    pub busy_entries: u64,
    pub protected_entries: u64,
    pub errors: Vec<String>,
}
/// Config/auth, current requests, recovery artifacts, pinned dependencies, and history roots belong here.
#[derive(Debug, Clone, Default)]
pub struct Protection {
    pub paths: Vec<PathBuf>,
}
/// Require the target and its ancestors to exist and reject symlinks and reparse points.
pub fn reject_reparse(path: &Path) -> Result<()> {
    check_path_ancestors(path, false)
}

/// Reject symlinks and reparse points among the target and its existing ancestors.
pub fn reject_reparse_existing_ancestors(path: &Path) -> Result<()> {
    check_path_ancestors(path, true)
}

fn check_path_ancestors(path: &Path, allow_missing: bool) -> Result<()> {
    for component in path.ancestors() {
        if !allow_missing && component.as_os_str().is_empty() {
            continue;
        }
        let meta = match fs::symlink_metadata(component) {
            Ok(meta) => meta,
            Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                let message = if allow_missing {
                    format!("reparse point rejected: {}", component.display())
                } else {
                    "cache path contains a reparse point".into()
                };
                return Err(Error::Invalid(message));
            }
        }
        if meta.file_type().is_symlink() {
            return Err(Error::Invalid("cache path contains symlink".into()));
        }
    }
    Ok(())
}

fn hex(name: &str, n: usize) -> bool {
    name.len() == n
        && name
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn related(path: &Path, protected: &[PathBuf]) -> bool {
    protected
        .iter()
        .any(|p| p.starts_with(path) || path.starts_with(p))
}
fn tree_info(path: &Path) -> Result<(SystemTime, u64)> {
    reject_reparse(path)?;
    let meta = fs::symlink_metadata(path)?;
    let mut latest = meta.modified()?;
    let mut size = if meta.is_file() { meta.len() } else { 0 };
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            let (mtime, bytes) = tree_info(&entry?.path())?;
            latest = latest.max(mtime);
            size = size.saturating_add(bytes);
        }
    } else if !meta.is_file() {
        return Err(Error::Invalid("nonregular cache entry".into()));
    }
    Ok((latest, size))
}
fn recovery_evidence(path: &Path) -> Result<bool> {
    reject_reparse(path)?;
    if path.is_file() {
        return Ok(path.file_name().is_some_and(|n| {
            [
                "core-execution.json",
                "cli-execution.json",
                "callbacks.jsonl",
                "identity.json",
                "request.json",
            ]
            .iter()
            .any(|name| n == *name)
        }));
    }
    for entry in fs::read_dir(path)? {
        if recovery_evidence(&entry?.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn protected_paths(protected: &Protection) -> Result<Vec<PathBuf>> {
    protected
        .paths
        .iter()
        .map(|p| {
            let absolute = std::path::absolute(p)?;
            if absolute.exists() {
                Ok(fs::canonicalize(absolute)?)
            } else {
                let parent = absolute.ancestors().find(|p| p.exists()).ok_or_else(|| {
                    Error::Invalid("protected path has no existing ancestor".into())
                })?;
                Ok(fs::canonicalize(parent)?.join(
                    absolute
                        .strip_prefix(parent)
                        .map_err(|_| Error::Invalid("invalid protection path".into()))?,
                ))
            }
        })
        .collect()
}
fn old_enough(time: SystemTime, now: SystemTime, days: u32) -> bool {
    now.duration_since(time)
        .is_ok_and(|age| age > Duration::from_secs(days as u64 * 86400))
}
/// The caller passes snapshot roots separately; their pin protocol is respected even if no path protection is supplied.
pub fn clean(
    cache: &Path,
    snapshot_roots: &[PathBuf],
    policy: &Policy,
    protected: &Protection,
    now: SystemTime,
) -> Result<Report> {
    policy.validate()?;
    let mut report = Report::default();
    if !policy.enabled {
        return Ok(report);
    }
    let protected = protected_paths(protected)?;
    let groups = [
        ("apk", policy.apk_days),
        ("downloads", policy.download_days),
        ("stage-catalog", policy.cache_days),
        ("campaign-catalog", policy.cache_days),
        ("processing-catalog", policy.cache_days),
        ("copilot", policy.cache_days),
        ("activity-assets/bundles", policy.cache_days),
        ("activity-assets/indices", policy.cache_days),
        ("activity-assets/exporter-archives", policy.download_days),
        ("activity-assets/exporters", policy.cache_days),
        ("activity-assets/exports", policy.cache_days),
        ("activity-assets/jobs", policy.cache_days),
    ];
    for (group, days) in groups {
        let root = cache.join(group);
        if !root.exists() {
            continue;
        }
        let action = (|| -> Result<()> {
            reject_reparse(&root)?;
            let guard = OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(root.join(if group == "apk" {
                    ".artifact.lock"
                } else {
                    ".cleanup.lock"
                }))?;
            if guard.try_lock_exclusive().is_err() {
                report.busy_entries += 1;
                return Ok(());
            }
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = entry.path();
                let directory_group = matches!(
                    group,
                    "activity-assets/exporters"
                        | "activity-assets/exports"
                        | "activity-assets/jobs"
                ) || group == "apk"
                    && (name.starts_with(".apk-") || name.starts_with(".cleanup-"));
                if directory_group != entry.file_type()?.is_dir() {
                    continue;
                }
                let retired = path.is_dir()
                    && name.strip_prefix(".cleanup-").is_some_and(|s| {
                        s.len() == 6 && s.bytes().all(|c| c.is_ascii_alphanumeric())
                    });
                let recognized = retired
                    || match group {
                        "apk" => {
                            ["latest.apk", "latest.part"].contains(&name.as_str())
                                || name.strip_prefix(".apk-").is_some_and(|s| {
                                    s.len() == 6 && s.bytes().all(|c| c.is_ascii_alphanumeric())
                                })
                        }
                        "downloads" => hex(&name, 64),
                        "stage-catalog" | "campaign-catalog" | "processing-catalog" => {
                            name.strip_suffix(".json").is_some_and(|s| hex(s, 40))
                        }
                        "copilot" => name.strip_suffix(".json").is_some_and(|s| hex(s, 64)),
                        "activity-assets/bundles" => name
                            .strip_suffix(".ab")
                            .is_some_and(|s| hex(s, 32) || hex(s, 64)),
                        "activity-assets/indices" => {
                            name.strip_suffix(".idx").is_some_and(|s| hex(s, 32))
                        }
                        "activity-assets/exporter-archives" => {
                            name.strip_suffix(".zip").is_some_and(|s| hex(s, 64))
                        }
                        "activity-assets/jobs" => hex(&name, 32),
                        _ => hex(&name, 64),
                    };
                if !recognized {
                    continue;
                }
                let result = (|| -> Result<()> {
                    reject_reparse(&path)?;
                    let canonical = fs::canonicalize(&path)?;
                    if related(&canonical, &protected) || recovery_evidence(&path)? {
                        report.protected_entries += 1;
                        return Ok(());
                    }
                    let (mut modified, size) = tree_info(&path)?;
                    if group == "apk" && name == "latest.apk" {
                        let used = root.join("latest.used");
                        if used.exists() {
                            reject_reparse(&used)?;
                            modified = modified.max(fs::metadata(&used)?.modified()?);
                        }
                    }
                    if !retired && !old_enough(modified, now, days) {
                        return Ok(());
                    }
                    if path.is_dir() {
                        let retired = root.join(format!(
                            ".cleanup-{}",
                            tempfile::Builder::new()
                                .prefix("")
                                .tempfile_in(&root)?
                                .path()
                                .file_name()
                                .unwrap()
                                .to_string_lossy()
                        ));
                        fs::rename(&path, &retired)?;
                        fs::remove_dir_all(retired)?;
                    } else {
                        fs::remove_file(&path)?;
                    }
                    report.removed_entries += 1;
                    report.freed_bytes = report.freed_bytes.saturating_add(size);
                    Ok(())
                })();
                if let Err(error) = result {
                    report.errors.push(format!("{group}/{name}: {error}"));
                }
            }
            Ok(())
        })();
        if let Err(error) = action {
            report.errors.push(format!("{group}: {error}"));
        }
    }
    for root in snapshot_roots {
        let result = (|| -> Result<()> {
            reject_reparse(root)?;
            let root = fs::canonicalize(root)?;
            let store = SnapshotStore::new(&root)?;
            let mut cores = Vec::new();
            let mut patched_cores = Vec::new();
            let mut candidates = Vec::new();
            for entry in fs::read_dir(&root)? {
                let entry = entry?;
                let id = entry.file_name().to_string_lossy().into_owned();
                if !hex(&id, 64) || !entry.path().is_dir() {
                    continue;
                }
                let path = fs::canonicalize(entry.path())?;
                if related(&path, &protected) {
                    report.protected_entries += 1;
                    continue;
                }
                let (mut modified, size) = tree_info(&path)?;
                let stamp = root.join(".pins").join(format!("{id}.lock"));
                if stamp.exists() {
                    reject_reparse(&stamp)?;
                    modified = modified.max(fs::metadata(&stamp)?.modified()?);
                }
                let pin = store.pin(&id)?;
                let kind = pin.snapshot.kind.clone();
                if kind == Kind::Core {
                    let version = pin
                        .snapshot
                        .core_version
                        .as_deref()
                        .unwrap_or("")
                        .split('.')
                        .map(|s| s.parse::<u64>())
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(|_| Error::Invalid("invalid cached Core version".into()))?;
                    cores.push((version, modified, id.clone()));
                } else if kind == Kind::PatchedCore {
                    let raw = pin.snapshot.core_version.as_deref().unwrap_or("");
                    let (base, patch) = raw.split_once("+patches.").ok_or_else(|| {
                        Error::Invalid("invalid cached patched Core version".into())
                    })?;
                    let mut version = base
                        .split('.')
                        .map(|s| s.parse::<u64>())
                        .collect::<std::result::Result<Vec<_>, _>>()
                        .map_err(|_| {
                            Error::Invalid("invalid cached patched Core version".into())
                        })?;
                    version.push(patch.parse::<u64>().map_err(|_| {
                        Error::Invalid("invalid cached patched Core version".into())
                    })?);
                    patched_cores.push((version, modified, id.clone()));
                }
                drop(pin);
                candidates.push((id, kind, modified, size));
            }
            cores.sort_by(|a, b| b.cmp(a));
            patched_cores.sort_by(|a, b| b.cmp(a));
            let keep: Vec<_> = cores
                .iter()
                .take(policy.core_keep)
                .map(|(_, _, id)| id)
                .collect();
            let keep_patched: Vec<_> = patched_cores
                .iter()
                .take(policy.core_keep)
                .map(|(_, _, id)| id)
                .collect();
            let latest = |kind| {
                candidates
                    .iter()
                    .filter(|(_, candidate, _, _)| *candidate == kind)
                    .max_by_key(|(id, _, modified, _)| (*modified, id))
                    .map(|(id, _, _, _)| id.clone())
            };
            let resource = latest(Kind::Resource);
            let hot_update = latest(Kind::HotUpdate);
            for (id, kind, _, size) in candidates {
                if kind == Kind::Core && keep.contains(&&id) {
                    continue;
                }
                if kind == Kind::PatchedCore && keep_patched.contains(&&id) {
                    continue;
                }
                if kind == Kind::Resource && resource.as_ref() == Some(&id)
                    || kind == Kind::HotUpdate && hot_update.as_ref() == Some(&id)
                {
                    continue;
                }
                match store.remove_unpinned(&id) {
                    Ok(true) => {
                        report.removed_entries += 1;
                        report.freed_bytes = report.freed_bytes.saturating_add(size);
                    }
                    Ok(false) => report.busy_entries += 1,
                    Err(error) => report.errors.push(format!("snapshot {id}: {error}")),
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            report
                .errors
                .push(format!("snapshot root {}: {error}", root.display()));
        }
    }
    Ok(report)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{io::ErrorKind, os::unix::fs::symlink};

    #[test]
    fn existing_ancestors_check_ignores_only_not_found() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing/child");
        reject_reparse_existing_ancestors(&missing).unwrap();
        assert!(matches!(
            reject_reparse(&missing),
            Err(Error::Io(error)) if error.kind() == ErrorKind::NotFound
        ));

        let link = root.path().join("link");
        symlink(missing, &link).unwrap();
        assert!(matches!(
            reject_reparse_existing_ancestors(&link.join("child")),
            Err(Error::Invalid(_))
        ));

        let file = root.path().join("file");
        fs::write(&file, []).unwrap();
        assert!(matches!(
            reject_reparse_existing_ancestors(&file.join("child")),
            Err(Error::Io(error)) if error.kind() == ErrorKind::NotADirectory
        ));
    }
}
